use super::*;
use std::{
    io::Write,
    os::fd::AsRawFd,
    path::Path,
    process::{Child, Stdio},
};

fn start(f: &Fixture) -> usize {
    f.spawn(built_ui(), &["--daemon-stdio"], &[])
}

#[test]
fn directory_candidates_keep_local_title_and_reload_on_an_unreachable_hub() {
    let f = Fixture::new(json!({"hubs":{
        "local":{"url":"local://","autoListen":false},
        "work":{"url":format!("http://127.0.0.1:{}", port()),"autoListen":false}
    }}));
    let meta = f.provider("delivered_unconfirmed");
    let plugin = f.state.join("plugins/fixture");
    let mut manifest = read_json(plugin.join("plugin.json"));
    manifest["pidBound"] = json!(false);
    manifest["reloadCommand"] = json!("/sync now");
    install_builtin_override(&f, "fixture", manifest);
    let options_path = plugin.join("options.json");
    let mut options = read_json(&options_path);
    options["sessions"] = json!([
        {"harness":"fixture","session_id":"session-1","cwd":"/workspace","needs_reload":true},
        {"harness":"fixture","session_id":"session-2468","cwd":"/"}
    ]);
    fs::write(options_path, options.to_string()).unwrap();
    f.recording_daemon();
    f.tool("cito_listen", json!({"hub":"local","about":"Review"}), meta);
    f.action_ok(json!({"op":"rename_session","harness":"fixture","session_id":"session-1","title":"Fixture"}));
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"session-1"}),
    );
    f.action_ok(json!({"op":"refresh_available"}));
    wait(|| {
        f.snapshot()["available"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                row["harness"] == "fixture"
                    && row["session_id"] == "session-1"
                    && row["custom_title"] == true
            })
    });
    // Compare the actual companion wire with the rows mounted by StoreTests.
    let pages = read_json(root().join("tests/macos/DirectoryCoverage.json"));
    for hub in ["work", "local"] {
        f.action_ok(json!({"op":"query_directory","mode":"directory","hub":hub,
            "harness_mode":"plugin","harness":"fixture","request_id":hub}));
        let frame = recorded_frame(&f, Duration::from_secs(20), |row| row["request_id"] == hub);
        assert_eq!(frame["op"], "directory", "{frame}");
        let recorded = pages
            .as_array()
            .unwrap()
            .iter()
            .find(|page| page["hub"] == hub && page["harness"] == "fixture")
            .unwrap();
        assert_eq!(frame["local_candidates"], recorded["local_candidates"]);
        assert_eq!(
            frame["query_outcome"]["status"],
            recorded["query_outcome"]["status"]
        );
    }
}

#[test]
fn companion_decodes_recorded_daemon_projections_and_exits_on_eof() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    let second = install_builtin_override(
        &f,
        "review",
        json!({"id":"review","kind":"agent-harness",
        "displayName":"Review Agent","tier":"experimental","command":["python3","./driver.py"]}),
    );
    fs::write(
        second.join("driver.py"),
        r#"import json, os, sys
request = json.loads(sys.stdin.readline())
caller = dict(harness='review', session_id='session-2', title='Native fixture',
              cwd=os.environ['HOME'], repo='acme/service', branch='review')
result = {'ok': True}
if request['op'] == 'resolve_caller':
    result['caller'] = caller
elif request['op'] == 'discover_sessions':
    result['sessions'] = [caller]
elif request['op'] == 'probe':
    result.update(status='alive', current_session_id='session-2')
elif request['op'] == 'setup_inspect':
    result.update(installed=False, configured=False, paths=[])
print(json.dumps(result))
"#,
    )
    .unwrap();
    let daemon = f.recording_daemon();
    f.tool("cito_listen", json!({"about":"Review"}), meta.clone());
    f.tool(
        "cito_listen",
        json!({"about":"Rollback"}),
        json!({"expected_harness":"review","expected_session_id":"session-2"}),
    );
    f.action_ok(json!({"op":"management_policy","hub":"local","policy":"ask"}));
    let pending = f.tool(
        "cito_manage_device",
        json!({"hub":"local","device":"local","action":"set_auto_listen","enabled":false}),
        meta.clone(),
    );
    assert_eq!(pending["status"], "approval_required");
    assert!(pending["approval_id"].is_string());
    let message = format!("Review\n{}\n**Full text retained.**", "x".repeat(600));
    let signal =
        f.tool("cito_send", json!({"to":"@self","message":message}), meta)["signal_id"].clone();
    f.action_ok(json!({"op":"open_settings","hub":"local","request_id":"settings"}));
    wait(|| f.snapshot()["unread_count"] == 1);
    let snapshot = f.snapshot();
    let approval = &snapshot["pending_approvals"][0];
    assert_eq!(
        approval["settlement"]["approval_id"],
        pending["approval_id"]
    );
    assert!(approval["target"]["revision"].is_number(), "{approval}");
    assert!(
        approval["settlement"]["control_revision"].is_null(),
        "An unresolved decision must not report an applied revision"
    );
    assert_eq!(
        approval["hub_authority"],
        snapshot["hubs"][0]["action_authority"]
    );

    let directory =
        f.action_ok(json!({"op":"query_directory","mode":"directory","request_id":"directory"}));
    let peers = directory["peers"].as_array().unwrap();
    let device = peers
        .iter()
        .find(|peer| peer["host_id"] == approval["target"]["host_id"])
        .unwrap();
    assert_eq!(
        approval["target"]["revision"],
        device["device_control"]["desired_revision"]
    );
    let duplicates: Vec<_> = peers
        .iter()
        .filter(|p| p["title"] == "Native fixture")
        .collect();
    assert_eq!(duplicates.len(), 2, "{directory}");
    assert_ne!(duplicates[0]["scoped_id"], duplicates[1]["scoped_id"]);
    assert_ne!(duplicates[0]["about"], duplicates[1]["about"]);
    let review = duplicates
        .iter()
        .find(|p| p["harness"] == "review")
        .unwrap();
    assert_eq!(
        (&review["repo"], &review["branch"]),
        (&json!("acme/service"), &json!("review"))
    );
    let page = f.action_ok(json!({"op":"open_directory","filter":"me","request_id":"page"}));
    let activity = |id: &str| {
        f.action_ok(json!({"op":"query_directory","mode":"activity","filter":"me","query":"Full text retained","request_id":id}))
    };
    let before = activity("activity-before");
    // The full-body Activity match must not be constrained by Find results.
    assert_eq!(before["peers"], json!([]));
    let row = &before["activity"][0];
    assert_eq!(row["signal_id"], signal);
    assert_eq!(row["message_truncated"], true);
    assert_eq!(row["unread"], true);
    assert!(row["body_generation"].is_string());
    f.action_ok(json!({"op":"ack_signals","hub":"local","signal_id":signal,"seq":row["seq"],"expected_row_generation":row["row_generation"]}));
    let after = activity("activity-after");
    assert_eq!(after["unread_count"], 0);
    assert_eq!(after["activity"][0]["unread"], false);
    assert_eq!(
        after["activity"][0]["body_generation"],
        row["body_generation"]
    );
    assert!(after["activity"][0]["row_generation"].is_null());
    f.action_ok(
        json!({"op":"read_activity_message","hub":"local","signal_id":signal,"seq":row["seq"],
        "expected_body_generation":row["body_generation"],"request_id":"body-after-mark-read"}),
    );
    for (op, token) in [
        ("mark_activity_read", "mark_read_snapshot"),
        ("clear_activity_history_protected", "clear_history_snapshot"),
    ] {
        let (status, _) = f.action(
            json!({"op":op,"request_id":op,"hub":"","filter":"me","query":"",
            "activity_snapshot":page["activity_bulk"][token]}),
        );
        assert_eq!(status, 400);
    }
    // Change the real target revision after review, before the approval is submitted.
    let changed = f.action_ok(json!({"op":"control","hub":"local",
        "command":{"kind":"device","host_id":approval["target"]["host_id"],"action":"set_auto_listen","enabled":true}}));
    assert!(
        changed["settlement"]["control_revision"].as_u64()
            > approval["target"]["revision"].as_u64()
    );
    let decision = f.action_ok(
        json!({"op":"approval_decide","hub":"local","decision":"approve",
        "approval_id":pending["approval_id"],"request_id":"changed-target"}),
    );
    let settlement = &decision["settlement"];
    assert_eq!(settlement["approval_id"], pending["approval_id"]);
    assert_eq!(settlement["decision_status"], "approved");
    assert_eq!(settlement["execution_status"], "superseded");
    // The decision was recorded; committed reports execution of the frozen command.
    assert_eq!(decision["committed"], false, "{decision}");
    assert!(settlement["control_revision"].is_null());
    let fixture_settings = |v: &Value| {
        v["op"] == "settings"
            && v["settings"]["hubs"][0]["name"] == "local"
            && v["settings"]["apps"].as_array().is_some_and(|apps| {
                apps.iter()
                    .any(|row| row["id"] == "fixture" && row["installed"] == true)
                    && apps.iter().any(|row| {
                        row["id"] == "review"
                            && row["installed"] == false
                            && row["status"] == "not_configured"
                    })
            })
    };
    // An initial or incremental state can arrive before the ownership check.
    let settled_update = |v: &Value| {
        v["op"] == "state"
            && v["settings"]["hubs"].is_array()
            && v["update"]["install_ownership"].is_string()
    };
    let mut frames = Vec::new();
    wait(|| {
        frames = ui_frames(&f);
        frames.iter().any(|v| {
            v["op"] == "state"
                && v["hubs"][0]["name"] == "local"
                && v["pending_approvals"][0]["settlement"]["approval_id"] == pending["approval_id"]
        }) && frames.iter().any(settled_update)
            && frames.iter().any(|v| {
                v["op"] == "state"
                    && v["source_op"] == "approval_decide"
                    && v["request_id"] == "changed-target"
                    && v["target"]["approval_id"] == pending["approval_id"]
                    && v["settlement"] == *settlement
                    && v["committed"] == false
            })
            && frames.iter().any(fixture_settings)
            && frames.iter().any(|v| {
                v["op"] == "directory"
                    && v["request_id"] == "page"
                    && v["activity"][0]["signal_id"] == signal
                    && v["peers"][0].is_object()
            })
            && frames.iter().any(|v| {
                v["op"] == "activity_message_body"
                    && v["request_id"] == "body-after-mark-read"
                    && v["message"] == message
            })
            && frames.iter().filter(|v| v["op"] == "error").count() == 2
    });
    // Incremental state frames can omit updates. Check the real full state
    // before replaying the same stream through the production companion.
    let full_state = frames.iter().find(|v| settled_update(v)).unwrap();
    assert_eq!(full_state["update"]["install_ownership"], "unmanaged");
    assert_eq!(
        full_state["update"]["unmanaged_reason"],
        "unsigned_or_dev_build"
    );
    let settings = frames.iter().find(|v| fixture_settings(v)).unwrap();
    assert_eq!(
        settings["settings"]["hubs"][0]["status"],
        snapshot["hubs"][0]["status"]
    );
    // StoreTests replays these same post-submit refusals with its own request IDs.
    let errors: Vec<_> = frames.iter().filter(|v| v["op"] == "error").collect();
    assert_eq!(
        json!(errors),
        read_json(root().join("tests/macos/ActivityRefusals.json"))
    );
    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    replay_daemon_frames(&f, "after-projections");
}

#[test]
fn companion_decodes_real_hub_device_rename_and_clear_readbacks() {
    let hub = Fixture::new(json!({}));
    let (_, port) = hub.hub();
    let mut f = Fixture::new(
        json!({"host_name":"Reported Desk", "default_hub":"work","hubs":{
            "local":{"url":"local://","enabled":false},
            "work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}
        }}),
    );
    f.env.remove("CITO_HOST_NAME");
    let agent = f.provider("delivered_unconfirmed");
    let daemon = f.recording_daemon();
    f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
    let session = f.tool("cito_listen", json!({"hub":"work","about":"Review"}), agent);
    let id = fs::read_to_string(f.state.join("host-id")).unwrap();
    let host = id.trim();
    let before = fs::read(&f.config).unwrap();
    let authority = f.snapshot()["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "work")
        .unwrap()["action_authority"]
        .clone();
    for (request, name, effective) in [
        ("rename-device", "Review Desk", "Review Desk"),
        ("clear-device", "", "Reported Desk"),
    ] {
        let receipt = f.action_ok(
            json!({"op":"set_device_host_name","hub":"work","host_id":host,
            "host_name":name,"request_id":request,"expected_authority":authority}),
        );
        assert_eq!(receipt["committed"], true, "{receipt}");
        assert_eq!(receipt["device_name"]["host_name"], effective);
        let directory_id = format!("directory-{request}");
        f.action_ok(json!({"op":"query_directory","mode":"directory","hub":"work","request_id":directory_id}));
        wait(|| {
            let frames = ui_frames(&f);
            frames.iter().any(|frame| {
                frame["request_id"] == request
                    && frame["operation"] == "set_device_host_name"
                    && frame["committed"] == true
                    && frame["target"] == json!({"hub":"work","host_id":host})
                    && frame["receipt_authority"] == authority
                    && frame["device_name"] == receipt["device_name"]
                    && frame["devices"].as_array().is_some_and(|devices| {
                        devices.iter().any(|device| {
                            device["is_local"] == true
                                && device["hub"] == "work"
                                && device["host_id"] == host
                                && device["host_name"] == effective
                        })
                    })
            }) && frames.iter().any(|frame| {
                frame["request_id"] == directory_id
                    && frame["op"] == "directory"
                    && frame["peers"].as_array().is_some_and(|peers| {
                        peers.iter().any(|peer| {
                            peer["listener_id"] == session["canonical_listener_id"]
                                && peer["host_name"] == effective
                        })
                    })
            })
        });
    }
    // A legacy summary can identify a live device without reporting a hostname.
    let id = cito_native::core::identity::listener_id("none#alice", "agent", "review");
    let mut reg = json!({"listener_id":id,"principal_id":"none#alice","owner_user":"alice","harness":"agent",
        "session_id":"review","host_id":"fleet-host-01","scope":"workspace","state":"ACTIVE","pad":""});
    // Leave room for the KV envelope and Hub ingress stamps, but not an overlay.
    reg["pad"] = json!("x".repeat((2 * 1024 * 1024 - 256) / 4 * 3 - 64 - reg.to_string().len()));
    let (status, response) = http(
        port,
        "/v1/rpc",
        Some(&json!({"op":"kv_put","key":id,"data":reg})),
    );
    assert_eq!(status, 200, "{response}");
    for (request, name) in [("name-legacy", "Temporary Desk"), ("clear-legacy", "")] {
        let receipt = f.action_ok(
            json!({"op":"set_device_host_name","hub":"work","host_id":"fleet-host-01",
            "host_name":name,"request_id":request,"expected_authority":authority}),
        );
        assert_eq!(receipt["committed"], true);
        let expected = (!name.is_empty()).then_some(name);
        assert_eq!(
            receipt["device_name"],
            json!({"host_id":"fleet-host-01","host_name":expected,
            "custom_host_name":expected,"reported_host_name":null,"reported_display_host_name":null,"supports_device_rename":true})
        );
        wait(|| {
            ui_frames(&f).iter().any(|frame| {
                frame["request_id"] == request
                    && frame["committed"] == true
                    && frame["receipt_authority"] == authority
                    && frame["device_name"] == receipt["device_name"]
                    && frame["target"] == json!({"hub":"work","host_id":"fleet-host-01"})
                    && frame["devices"].as_array().is_some_and(|rows| {
                        rows.iter().any(|device| {
                            device["host_id"] == "fleet-host-01" && device["host_name"] == name
                        })
                    })
            })
        });
    }
    assert_eq!(fs::read(&f.config).unwrap(), before);
    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    replay_daemon_frames(&f, "after-device-renames");
}

#[test]
fn companion_decodes_sent_activity_and_publication_settlements() {
    let remote = Fixture::new(json!({}));
    let (_, port) = remote.hub();
    let hubs =
        json!({"hubs":{"work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}});
    let f = Fixture::new(hubs.clone());
    let peer = Fixture::new(hubs);
    let agent = f.provider("delivered_unconfirmed");
    let mut peer_agent = peer.provider("delivered_unconfirmed");
    let options = peer.state.join("plugins/fixture/options.json");
    let mut config = read_json(&options);
    config["session_id"] = json!("remote-review");
    fs::write(options, config.to_string()).unwrap();
    peer_agent["expected_session_id"] = config["session_id"].clone();
    // A headless protocol client owns the companion side of this live pipe.
    // HTTP drives the initial pages. Once the attached client owns the visit,
    // it requests subsequent pages and submits the two protected mutations.
    let client = f.dir.join("activity-client");
    script(
        &client,
        r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
home = Path(os.environ['HOME'])
# A replacement process cannot continue a previous connection's transcript.
with (home / 'ui-frames').open('x') as log:
    for line in sys.stdin:
        log.write(line)
        log.flush()
        frame = json.loads(line)
        request = frame.get('request_id')
        if frame['op'] == 'state' and 'hubs' in frame:
            authorities = {h['name']: h['action_authority'] for h in frame['hubs']}
        if request == 'sent-before-follow-up':
            row = frame['activity'][0]
            action = dict(op='send_signal', request_id='follow-up', hub=row['hub'],
                          to=row['target_scoped_id'], message='Follow-up review',
                          expected_authority=authorities[row['hub']], idempotency_key='follow-up')
            (home / 'follow-up.json').write_text(json.dumps(action))
            print(json.dumps(action), flush=True)
        elif request == 'sent-before-clear':
            action = dict(op='clear_activity_history_protected', request_id='sent-clear',
                          hub=frame['activity_hub'], filter=frame['activity_filter'], query=frame['activity_query'],
                          activity_snapshot=frame['activity_bulk']['clear_history_snapshot'])
            (home / 'sent-clear.json').write_text(json.dumps(action))
            print(json.dumps(action), flush=True)
        elif request in ('follow-up', 'sent-clear') and frame.get('committed'):
            print(json.dumps(dict(op='query_directory', mode='activity', filter='sent',
                                  request_id='after-' + request)), flush=True)
        elif request == 'sent-ack' and frame['op'] == 'error':
            print(json.dumps(dict(op='query_directory', mode='activity', filter='sent',
                                  request_id='sent-before-clear')), flush=True)
        elif request == 'after-sent-clear' and frame['op'] == 'directory':
            print(json.dumps(dict(op='query_directory', mode='activity', filter='all',
                                  request_id='all-after-clear')), flush=True)
"#,
    );
    let daemon = f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", client.to_str().unwrap()),
    ]);
    wait(|| !ui_frames(&f).is_empty());
    peer.daemon(&[]);
    let listen = |device: &Fixture, hub, meta| {
        device.tool("cito_listen", json!({"hub":hub,"about":"Review"}), meta)
    };
    let local = listen(&f, "local", agent.clone());
    listen(&f, "work", agent.clone());
    let target = listen(&peer, "work", peer_agent);
    let frame = |id: &str| {
        let mut result = None;
        wait(|| {
            result = ui_frames(&f).into_iter().find(|v| v["request_id"] == id);
            result.is_some()
        });
        result.unwrap()
    };
    let page = |id: &str, filter: &str| {
        let result = frame(id);
        assert_eq!(result["op"], "directory", "{result}");
        assert_eq!(result["activity_filter"], filter);
        assert_eq!(result["activity_supports_sent"], true);
        result
    };
    let query = |id, filter| {
        f.action_ok(
            json!({"op":"query_directory","mode":"activity","request_id":id,"filter":filter}),
        );
        page(id, filter)
    };
    assert!(ui_frames(&f)
        .iter()
        .any(|v| v["op"] == "state" && v["activity_supports_sent"] == true));
    let original = f.action_ok(json!({"op":"send_signal","hub":"local",
        "to":local["listener_id"],"message":"Human to local agent"}));
    let send_as_agent = |hub, to: &Value, message| {
        f.tool(
            "cito_send",
            json!({"hub":hub,"to":to,"message":message}),
            agent.clone(),
        )
    };
    let outgoing = send_as_agent("work", &target["listener_id"], "Agent to remote agent");
    let incoming = send_as_agent("local", &json!("@self"), "Agent to local Human");
    let raw_id = |receipt: &Value, expected_hub| {
        let (hub, id) = cito_native::core::identity::ReferenceClass::Signal
            .split_qualified(receipt["signal_id"].as_str().unwrap())
            .unwrap_or_else(|| panic!("Missing Hub-qualified receipt ID: {receipt}"));
        assert_eq!(hub, expected_hub);
        json!(id)
    };
    let state = f.db("state.sqlite");
    let stored = |table, hub, receipt: &Value| {
        state.query(
            match table {
                "received" => "SELECT activity_hidden,acknowledged_at_ms FROM local_signals WHERE hub=? AND signal_id=? AND seq=?",
                "outbound" => "SELECT activity_hidden FROM local_outbound_activity WHERE hub=? AND signal_id=? AND seq=?",
                _ => unreachable!(),
            },
            &[json!(hub), raw_id(receipt, hub), receipt["seq"].clone()],
        ).unwrap()
    };
    wait(|| {
        // A dedup check before polling has retained the echo would pass even
        // if Activity simply returned every stored row.
        stored("received", "local", &original).len() == 1
            && stored("received", "local", &incoming).len() == 1
            && stored("outbound", "local", &original).len() == 1
            && stored("outbound", "local", &incoming).len() == 1
            && stored("outbound", "work", &outgoing).len() == 1
    });
    let all = query("all-before-follow-up", "all");
    let sent = query("sent-before-follow-up", "sent");
    assert_eq!(sent["activity_total"], 1);
    let selected = &sent["activity"][0];
    assert_eq!(selected["signal_id"], raw_id(&original, "local"));
    assert_eq!(selected["seq"], original["seq"]);
    assert_eq!(selected["outbound"], true);
    assert_eq!(selected["sent_by_me"], true);
    assert_eq!(selected["can_follow_up"], true, "{selected}");
    assert_eq!(selected["follow_up_unavailable_reason"], Value::Null);
    assert_eq!(selected["target_scoped_id"], local["listener_id"]);
    assert_eq!(selected["delivery_hint"], "live_stream");

    let all_rows = all["activity"].as_array().unwrap();
    assert_eq!(all["activity_total"], 3);
    assert_eq!(all_rows.len(), 3);
    for (hub, receipt, outbound, sent_by_me, for_me) in [
        ("local", &original, false, true, false),
        ("work", &outgoing, true, false, false),
        ("local", &incoming, false, false, true),
    ] {
        let matches: Vec<_> = all_rows
            .iter()
            .filter(|row| row["hub"] == hub && row["seq"] == receipt["seq"])
            .collect();
        assert_eq!(matches.len(), 1, "{all}");
        let row = matches[0];
        assert_eq!(row["signal_id"], raw_id(receipt, hub));
        assert_eq!(row["outbound"], outbound);
        assert_eq!(row["sent_by_me"], sent_by_me);
        assert_eq!(row["for_me"], for_me);
        assert_eq!(row["unread"], for_me);
        assert_eq!(row["delivery_hint"], "live_stream");
        if hub == "work" {
            assert_eq!(row["target_scoped_id"], target["listener_id"]);
        } else if sent_by_me {
            assert_eq!(row["target_scoped_id"], selected["target_scoped_id"]);
        }
    }

    let receipt = frame("follow-up");
    assert_eq!(receipt["op"], "composer_result", "{receipt}");
    assert_eq!(receipt["source_op"], "send_signal");
    assert_eq!(receipt["committed"], true, "{receipt}");
    let request = read_json(f.home.join("follow-up.json"));
    assert_eq!(request["to"], selected["target_scoped_id"]);
    assert_eq!(receipt["receipt_authority"], request["expected_authority"]);
    assert_eq!(receipt["target"]["to"], request["to"]);
    let refreshed = frame("after-follow-up");
    assert_eq!(refreshed["activity_filter"], "sent");
    assert_eq!(refreshed["activity_total"], 2, "{refreshed}");
    let published_row = refreshed["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["signal_id"] == raw_id(&receipt, "local"))
        .unwrap();
    assert_eq!(
        published_row["target_scoped_id"],
        selected["target_scoped_id"]
    );
    let follow_up = json!({"signal_id":receipt["signal_id"],"seq":published_row["seq"]});
    assert_ne!(follow_up["seq"], original["seq"]);
    let published = f
        .db("hub.sqlite")
        .query(
            "SELECT CAST(data AS TEXT) AS data FROM hub_signals WHERE seq=? AND signal_id=?",
            &[follow_up["seq"].clone(), raw_id(&follow_up, "local")],
        )
        .unwrap();
    let payload: Value = serde_json::from_str(published[0]["data"].as_str().unwrap()).unwrap();
    assert_eq!(payload["message"], "Follow-up review");
    assert_eq!(payload["to"], local["canonical_listener_id"]);
    for key in ["in_reply_to", "parent_seq"] {
        assert!(request.get(key).is_none(), "{request}");
        assert!(payload[key].is_null(), "{payload}");
    }
    wait(|| stored("received", "local", &follow_up).len() == 1);
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"session-1"}),
    );

    let (status, rejected) = f.action(json!({"op":"ack_signals","request_id":"sent-ack",
        "hub":"local","filter":"sent","ack_all":true}));
    assert_eq!(status, 400, "{rejected}");
    assert_eq!(
        rejected["error"],
        "INVALID_INPUT: Sent Activity cannot be marked read"
    );
    let refusal = frame("sent-ack");
    assert_eq!(refusal["op"], "error");
    assert_eq!(refusal["source_op"], "ack_signals");
    assert_eq!(refusal["ok"], false);
    assert_eq!(refusal["error"], "Sent Activity cannot be marked read");

    let sent = page("sent-before-clear", "sent");
    assert_eq!(sent["activity_total"], 2);
    for row in sent["activity"].as_array().unwrap() {
        assert_eq!(row["can_follow_up"], false, "{row}");
        assert_eq!(row["follow_up_unavailable_reason"], "recipient_unavailable");
    }
    let bulk = &sent["activity_bulk"];
    assert_eq!(bulk.get("mark_read_snapshot"), Some(&Value::Null));
    assert!(bulk["clear_history_snapshot"].is_string(), "{bulk}");
    let cleared = frame("sent-clear");
    assert_eq!(
        read_json(f.home.join("sent-clear.json")),
        json!({"op":"clear_activity_history_protected","request_id":"sent-clear",
        "hub":sent["activity_hub"],"filter":"sent","query":sent["activity_query"],
        "activity_snapshot":bulk["clear_history_snapshot"]})
    );
    assert_eq!(cleared["op"], "state", "{cleared}");
    assert_eq!(cleared["source_op"], "clear_activity_history_protected");
    assert_eq!(cleared["committed"], true);
    let refreshed = frame("after-sent-clear");
    assert_eq!(refreshed["activity_filter"], "sent");
    assert_eq!(refreshed["activity"], json!([]));
    let all = page("all-after-clear", "all");
    let remaining = all["activity"].as_array().unwrap();
    assert_eq!(remaining.len(), 2, "{all}");
    assert!(remaining
        .iter()
        .any(|row| row["signal_id"] == raw_id(&outgoing, "work") && row["outbound"] == true));
    assert!(remaining
        .iter()
        .any(|row| row["signal_id"] == raw_id(&incoming, "local") && row["unread"] == true));
    for receipt in [&original, &follow_up] {
        for side in ["received", "outbound"] {
            assert_eq!(
                stored(side, "local", receipt)[0]["activity_hidden"],
                1,
                "{side}"
            );
        }
    }
    assert!(stored("received", "local", &incoming)[0]["acknowledged_at_ms"].is_null());

    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    replay_daemon_frames(&f, "after-sent-clear");
}

fn correlated_frame(f: &Fixture, request: &str, op: &str) -> Value {
    let mut result = None;
    wait(|| {
        result = ui_frames(f)
            .into_iter()
            .find(|v| v["request_id"] == request && v["op"] == op);
        result.is_some()
    });
    result.unwrap()
}

fn spawn_oidc_hub(host: &Fixture, issuer: &str, data_dir: &Path) -> (usize, String) {
    let hub_port = port();
    let hub = host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            issuer,
            "--client-id",
            "client",
        ],
        &[],
    );
    wait(|| {
        assert!(!host.exited(hub), "OIDC test Hub exited");
        std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok()
    });
    (hub, format!("http://127.0.0.1:{hub_port}"))
}

#[test]
fn companion_round_trips_hub_visibility_and_private_reply_advisory() {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    use std::os::unix::fs::PermissionsExt;

    let host = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&host);
    let (_, url) = spawn_oidc_hub(&host, &issuer, &host.state.join("hub"));
    let signing_key =
        EncodingKey::from_rsa_pem(include_bytes!("../../hub/fixtures/rsa-private.pem")).unwrap();
    let client = |user: &str| {
        let f = Fixture::new(json!({"default_hub":"work","hubs":{
            "work":{"url":url,"authMode":"oidc","issuer":issuer,"clientId":"client","autoListen":false},
            "personal":{"url":"https://personal.example.com","authMode":"token","token":"fixture-access-token","enabled":false}
        }}));
        let now = cito_native::plugins::now_ms() / 1000;
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("fixture".into());
        let token = encode(
            &header,
            &json!({"iss":issuer,"sub":user,"aud":"client","iat":now,
            "exp":now+600,"preferred_username":user}),
            &signing_key,
        )
        .unwrap();
        let path = f.state.join("oidc-token-work.json");
        fs::write(
            &path,
            json!({"id_token":token,"issuer":issuer,"client_id":"client","hub_endpoint":url,"expires_at":now+600,
            "verified_user":user,"verified_principal_id":format!("oidc:{issuer}|{user}"),
            "token_sha256":cito_native::core::identity::hash(&token)})
            .to_string(),
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        f
    };
    let f = client("alice");
    let peer = client("bob");
    let meta = peer.provider("delivered_unconfirmed");
    peer.daemon(&[]);
    wait(|| {
        peer.snapshot()["hubs"].as_array().is_some_and(|hubs| {
            hubs.iter().any(|hub| {
                hub["name"] == "work"
                    && hub["status"] == "connected"
                    && hub["capabilities"]["auth_valid"] == true
            })
        })
    });
    let listener = peer.tool(
        "cito_listen",
        json!({"hub":"work","scope":"workspace","about":"Review the deployment"}),
        meta,
    );
    let recorder = f.dir.join("visibility-client");
    script(
        &recorder,
        r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
home = Path(os.environ['HOME'])
with (home / 'ui-frames').open('x') as log:
    sent = False
    for line in sys.stdin:
        frame = json.loads(line)
        if frame['op'] == 'whoami':
            # This inspection result is not part of Swift's IncomingFrame enum.
            tmp = home / 'identity.tmp'
            tmp.write_text(line)
            tmp.replace(home / 'identity.json')
            continue
        log.write(line)
        log.flush()
        if not sent and frame['op'] == 'state' and any(
                hub['name'] == 'work' and hub.get('human_can_set_scope') for hub in frame.get('hubs', [])):
            sent = True
            for op, hub, request, extra in (
                ('whoami', 'work', 'identity', {}),
                ('export_hub_invite', 'work', 'team-invite', {}),
                ('export_hub_invite', 'personal', 'redacted-invite', {}),
                ('export_hub_invite', 'personal', 'credential-invite', {'include_token': True}),
            ):
                print(json.dumps(dict(op=op, request_id=request, hub=hub, **extra)), flush=True)
"#,
    );
    let daemon = f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", recorder.to_str().unwrap()),
    ]);
    let frame = |request: &str, op: &str| correlated_frame(&f, request, op);
    let identity_path = f.home.join("identity.json");
    wait(|| identity_path.is_file());
    let identity = read_json(identity_path);
    assert_eq!(identity["request_id"], "identity");
    assert_eq!(identity["op"], "whoami", "{identity}");
    assert_eq!(identity["principal_id"], format!("oidc:{issuer}|alice"));
    assert_eq!(identity["human_scope"], "self");
    assert_eq!(identity["default_session_scope"], "self");
    for (request, hub, mode, includes_token) in [
        ("team-invite", "work", "oidc", false),
        ("redacted-invite", "personal", "token", false),
        ("credential-invite", "personal", "token", true),
    ] {
        let invite = frame(request, "export_hub_invite");
        assert_eq!(invite["ok"], true, "{invite}");
        assert_eq!(invite["hub"], hub);
        assert_eq!(invite["auth_mode"], mode);
        assert_eq!(invite["includes_token"], includes_token);
        assert_eq!(
            invite["invite"]
                .as_str()
                .unwrap()
                .contains("fixture-access-token"),
            includes_token
        );
        if request == "redacted-invite" {
            assert!(invite["notice"].is_string(), "{invite}");
        }
        assert!(!invite["notice"]
            .as_str()
            .unwrap_or_default()
            .contains("fixture-access-token"));
    }
    let work = |snapshot: &Value| {
        snapshot["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap()
            .clone()
    };
    let before = work(&f.snapshot());
    f.action_ok(json!({"op":"setup_save_hub","request_id":"session-default","name":"work","original_name":"work",
        "edit":true,"expected_profile_generation":before["profile_generation"],"expected_url":url,
        "config":{"auth_mode":"oidc","default_session_scope":"workspace"}}));
    let saved = frame("session-default", "settings");
    assert_eq!(saved["committed"], true, "{saved}");
    let live = work(&saved["settings"]);
    assert_eq!(live["default_session_scope"], "workspace");
    assert_eq!(live["auto_listen"], false);
    // The local Settings commit can lead the reconnecting Hub's Inbox sample.
    wait(|| work(&f.snapshot())["human_can_set_scope"] == true);
    assert_eq!(work(&f.snapshot())["human_scope"], "self");
    let apply_inbox_scope = |scope, request| {
        let inbox = work(&f.snapshot());
        f.action_ok(json!({"op":"human_inbox_update","hub":"work","request_id":request,"scope":scope,
            "expected_authority":inbox["action_authority"],"expected_node_id":inbox["human_listener_id"],
            "expected_control_revision":inbox["human_control_revision"]}));
        let updated = frame(request, "state");
        assert_eq!(updated["committed"], true, "{updated}");
        let live = work(&updated);
        assert_eq!(live["human_scope"], scope);
        assert_eq!(live["default_session_scope"], "workspace");
    };
    apply_inbox_scope("workspace", "share-inbox");
    apply_inbox_scope("self", "hide-inbox");
    f.action_ok(json!({"op":"open_directory","mode":"directory","hub":"work"}));
    let (status, sent) = f.action(
        json!({"op":"send_signal","request_id":"private-thread","hub":"work",
        "to":listener["listener_id"],"message":"Review the test result"}),
    );
    assert_eq!(status, 200, "{sent}");
    let publication = frame("private-thread", "composer_result");
    assert_eq!(publication["committed"], true, "{publication}");
    assert_eq!(publication["signal_id"], sent["signal_id"]);
    assert_eq!(publication["warning"], sent["warning"]);
    assert!(publication["warning"]
        .as_str()
        .unwrap()
        .contains("up to 7 days"));
    assert!(publication["maintenance_warning"].is_null());

    let open = Fixture::new(json!({}));
    let (_, open_port) = open.hub();
    // The reviewed invite choice is local, not read from the invite.
    let invite = format!("cito setup --hub studio --url http://127.0.0.1:{open_port} --auth none");
    let review = f.action_ok(json!({"op":"paste_hub_invite","invite":invite,"parse_only":true}));
    f.action_ok(json!({"op":"setup_save_hub","request_id":"add-without-auto","set_default":false,"auto_listen":false,
        "expected_name":review["config"]["resolved_name"],"reviewed_invite":{
            "invite":invite,"revision":review["config"]["review"]["revision"],"changes":{}
        }}));
    let joined = frame("add-without-auto", "settings");
    assert_eq!(joined["committed"], true, "{joined}");
    let settings = &joined["settings"];
    let studio = settings["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "studio")
        .unwrap();
    assert_eq!(studio["auto_listen"], false);
    assert_eq!(studio["is_default"], false);
    assert_eq!(work(settings)["is_default"], true);

    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    replay_daemon_frames(&f, "after-team-visibility");
}

#[test]
fn companion_round_trips_disabled_automatic_and_offline_pinned_invites() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};
    let host = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&host);
    let engine = HubEngine::open(&host.dir.join("remote")).unwrap();
    let public = engine
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("none", None, None, None).unwrap(),
        )
        .unwrap();
    let url = format!("http://127.0.0.1:{}", public.port());
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "personal":{"url":url,"authMode":"none","autoListen":false}}}),
    );
    let daemon = f.recording_daemon();
    let join = |name: &str, invite: &str, mode: &str, pinned: bool, listen: bool| {
        let request = format!("review-{name}");
        f.action_ok(
            json!({"op":"paste_hub_invite","request_id":request,"invite":invite,
            "parse_only":true,"resolve_auth":true,"changes":{}}),
        );
        let config = &correlated_frame(&f, &request, "hub_invite")["config"];
        assert_eq!(config["auth_mode"], mode);
        assert_eq!(config["review"]["auth_mode_pinned"], pinned);
        assert_eq!(config["resolved_name"], name);
        let mut save = json!({"op":"setup_save_hub","request_id":name,"set_default":false,"auto_listen":listen,
            "expected_name":config["resolved_name"],"reviewed_invite":{"invite":invite,"changes":{},
            "revision":config["review"]["revision"]}});
        if !pinned {
            save["expected_auth_mode"] = config["auth_mode"].clone();
        }
        f.action_ok(save);
        let frame = correlated_frame(&f, name, "settings");
        assert_eq!(frame["committed"], true, "{frame}");
        let row = frame["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == name)
            .unwrap();
        assert_eq!(row["auth_mode"], mode);
        assert_eq!(row["auto_listen"], listen);
        let profile = &read_json(&f.config)["hubs"][name];
        assert_eq!(profile["authMode"], mode);
        assert_eq!(profile["autoListen"], listen);
        frame
    };
    // Bind all three endpoints before taking the pinned Hub offline so its
    // port cannot be reused by either automatic profile.
    let automatic = [("work", false), ("studio", true)].map(|(name, listen)| {
        let (hub, endpoint) = spawn_oidc_hub(&host, &issuer, &host.state.join(name));
        (name, listen, hub, endpoint)
    });
    public.shutdown();
    let rejoined = join("personal", &url, "none", true, false);
    assert!(rejoined["warning"]
        .as_str()
        .unwrap()
        .contains("Cito will retry automatically"));
    for (name, listen, hub, endpoint) in automatic {
        let invite = json!({"name":name,"url":endpoint,"enabled":false}).to_string();
        let saved = join(name, &invite, "oidc", false, listen);
        assert!(saved["warning"].is_null());
        assert_eq!(read_json(&f.config)["hubs"][name]["enabled"], false);
        let request = format!("enable-{name}");
        f.action_ok(
            json!({"op":"setup_toggle_hub","request_id":request,"hub":name,"enabled":true}),
        );
        let state = correlated_frame(&f, &request, "state");
        assert_eq!(state["committed"], true);
        let row = state["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == name)
            .unwrap();
        assert_eq!(row["enabled"], true);
        assert_eq!(row["auth_mode"], "oidc");
        assert_eq!(row["auto_listen"], listen);
        assert_eq!(read_json(&f.config)["hubs"][name]["authMode"], "oidc");
        host.stop(hub);
    }
    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    replay_daemon_frames(&f, "after-invite-access");
    engine.shutdown();
}

#[test]
fn redacted_token_invite_accepts_only_the_reviewed_endpoint_and_token() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};
    let f = Fixture::new(json!({}));
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let token = "fixture-shared-key";
    let auth = HubAuth::new("token", Some(token.into()), None, None).unwrap();
    let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let url = format!("http://127.0.0.1:{}", server.port());
    let source =
        Fixture::new(json!({"hubs":{"work":{"url":url,"authMode":"token","token":token}}}));
    let (ok, invite, notice) =
        source.command(NATIVE, &["setup", "--print-invite", "--hub", "work"], "");
    assert!(ok && notice.contains("Redacted") && !invite.contains(token));
    let daemon = f.recording_daemon();
    let preview = |mut intent: Value, id: &str| {
        intent["op"] = json!("paste_hub_invite");
        intent["parse_only"] = json!(true);
        intent["request_id"] = json!(id);
        let result = f.action_ok(intent);
        assert!(!result.to_string().contains(token));
        wait(|| {
            ui_frames(&f).iter().any(|frame| {
                frame["op"] == "hub_invite"
                    && frame["request_id"] == id
                    && frame["config"] == result["config"]
            })
        });
        result["config"].clone()
    };
    let initial = preview(
        json!({"invite":invite.trim(),"changes":{},"resolve_auth":true}),
        "redacted",
    );
    assert_eq!(initial["auth_mode"], "token");
    assert_eq!(initial["review"]["has_invite_token"], false);
    let mut intent = json!({"invite":invite.trim(),"revision":initial["review"]["revision"],
        "changes":{"token":token},"token_url":initial["url"]});
    let edited = preview(intent.clone(), "entered");
    assert_ne!(initial["review"]["revision"], edited["review"]["revision"]);
    intent["revision"] = edited["review"]["revision"].clone();
    let mut save = json!({"op":"setup_save_hub","request_id":"join-token","expected_name":initial["resolved_name"],
        "set_default":false,"auto_listen":true,"expected_auth_mode":initial["auth_mode"],"reviewed_invite":intent});
    let mut wrong = save.clone();
    wrong["reviewed_invite"]["token_url"] = json!(format!("{url}/other"));
    assert_eq!(f.action(wrong).0, 400);
    f.action_ok(json!({"op":"open_settings","hub":"local","request_id":"review-access"}));
    let mut stale = save.clone();
    stale["request_id"] = json!("stale-access");
    stale["expected_auth_mode"] = json!("none");
    let (status, refusal) = f.action(stale);
    assert_eq!(status, 400, "{refusal}");
    wait(|| {
        let Some(frame) = ui_frames(&f)
            .into_iter()
            .find(|frame| frame["request_id"] == "stale-access")
        else {
            return false;
        };
        assert_eq!(frame["op"], "settings");
        assert_eq!(frame["source_op"], "setup_save_hub");
        assert_eq!(frame["committed"], false);
        assert_eq!(frame["error_code"], "STALE_GENERATION");
        assert_eq!(
            refusal["error"],
            format!("STALE_GENERATION: {}", frame["error"].as_str().unwrap())
        );
        true
    });
    save["request_id"] = json!("confirmed-token");
    let result = f.action_ok(save);
    assert_eq!(result["committed"], true);
    assert!(result["warning"].is_null());
    let raw = read_json(&f.config);
    let saved = &raw["hubs"][initial["resolved_name"].as_str().unwrap()];
    assert_eq!(saved["url"], url);
    assert_eq!(saved["token"], token);
    assert_eq!(saved["autoListen"], true);
    wait(|| {
        ui_frames(&f)
            .iter()
            .any(|frame| frame["request_id"] == "confirmed-token" && frame["committed"] == true)
    });
    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    assert!(!ui_frames(&f)
        .iter()
        .any(|frame| frame.to_string().contains(token)));
    replay_daemon_frames(&f, "after-token-review");
    server.shutdown();
    engine.shutdown();
}

#[test]
fn legacy_hub_rename_refusal_is_correlated_on_the_companion_pipe() {
    let p = port();
    let f = Fixture::new(
        json!({"host_name":"Reported Desk","default_hub":"work","hubs":{
            "local":{"url":"local://","enabled":false}, "work":{"url":format!("http://127.0.0.1:{p}")}
        }}),
    );
    // Only the missing legacy capability is doubled. The production daemon
    // processes the historical refusal; the production companion decodes it.
    let legacy = r#"
import http.server, json, socketserver, sys
class Hub(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        op = request['op']
        if op == 'device_set_host_name':
            print(json.dumps(request), flush=True)
        body = json.dumps(dict(ok=False, error=dict(code='INVALID_INPUT',
                         message='Unknown hub RPC op: ' + op))).encode()
        self.send_response(400)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
# Bind loopback without HTTPServer's reverse DNS lookup.
class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
with Server(('127.0.0.1', int(sys.argv[1])), Hub) as server:
    print(json.dumps(dict(op='ready')), flush=True)
    server.serve_forever()
"#;
    let server = f.spawn("python3", &["-c", legacy, &p.to_string()], &[]);
    wait(|| {
        assert!(!f.exited(server), "{}", f.output(server, true));
        f.frames_for(server, "ready").next().is_some()
    });
    let daemon = f.recording_daemon();
    let before = fs::read(&f.config).unwrap();
    let (status, receipt) = f.action(json!({"op":"set_device_host_name","hub":"work",
        "request_id":"legacy-rename","host_id":"desk","host_name":"Review Desk"}));
    assert_ne!(status, 200, "{receipt}");
    assert_eq!(receipt["error_code"], "UNSUPPORTED", "{receipt}");
    assert_eq!(
        f.frames_for(server, "device_set_host_name")
            .collect::<Vec<_>>(),
        [
            json!({"op":"device_set_host_name","params":{"host_id":"desk","host_name":"Review Desk"}})
        ]
    );
    wait(|| {
        ui_frames(&f).iter().any(|frame| {
            frame["request_id"] == "legacy-rename"
                && frame["op"] == "error"
                && frame["error_code"] == "UNSUPPORTED"
                && frame["target"] == json!({"hub":"work","host_id":"desk"})
                && frame["committed"] == false
        })
    });
    assert_eq!(fs::read(&f.config).unwrap(), before);
    f.signal(daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(daemon, REOPEN_TIMEOUT).success());
    replay_daemon_frames(&f, "after-legacy-refusal");
}

#[test]
fn malformed_frames_do_not_desynchronize_the_companion_and_eof_never_echoes_quit() {
    let _desktop = desktop_process_lock();
    let f = Fixture::new(json!({}));
    let daemon = f.daemon(&[]);
    let ui = start(&f);
    f.send(ui, f.snapshot());
    for id in ["before", "after"] {
        if id == "after" {
            f.send_raw(ui, b"{malformed\n");
            f.send(ui, json!({"op":"state","hubs":17,"listeners":[]}));
        }
        reopen_barrier(&f, ui, id);
    }
    f.eof(ui);
    assert!(f.wait_for_exit(ui, REOPEN_TIMEOUT).success());
    assert_eq!(f.frames_for(ui, "quit").count(), 0);
    let diagnostics = f.output(ui, true);
    assert_eq!(
        diagnostics
            .matches("Invalid daemon frame envelope.")
            .count(),
        1,
        "{diagnostics}"
    );
    assert_eq!(
        diagnostics
            .matches("Invalid daemon frame projection.")
            .count(),
        1,
        "{diagnostics}"
    );
    assert!(!f.exited(daemon));
}

#[test]
fn standalone_staged_offer_emits_one_correlated_restart_confirmation() {
    let _desktop = desktop_process_lock();
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let ui = start(&f);
    // Use the producer's snapshot shape, advancing only the update offer. No
    // external download/install or actual restart is initiated in this test.
    let mut state = f.snapshot();
    let request = "staged-restart-test";
    state["update"]["install_ownership"] = json!("standalone_managed");
    state["update"]["progress"] = json!("staged");
    state["update"]["restart_request"] = json!(request);
    f.send(ui, state.clone());
    f.send(ui, state);
    reopen_barrier(&f, ui, "barrier");
    assert_eq!(
        f.frames_for(ui, "confirm_staged_restart")
            .collect::<Vec<_>>(),
        vec![
            json!({"op":"confirm_staged_restart","request_id":request,"restart_request":request,"confirm":true}),
        ]
    );
    f.eof(ui);
    assert!(f.wait_for_exit(ui, REOPEN_TIMEOUT).success());
    assert_eq!(f.frames_for(ui, "quit").count(), 0);
}

#[test]
fn daemon_pipe_rejects_oversized_and_malformed_actions_without_losing_the_next_action() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    let peer = f.dir.join("request-limit-peer");
    // Raw wire peer, not a stand-in for the Swift app: its outbound encoder
    // rejects oversized actions locally, so inject at the daemon's actual pipe.
    script(
        &peer,
        r#"#!/usr/bin/env python3
import json, os, sys
sent = False
with open(os.path.join(os.environ['HOME'], 'ui-frames'), 'a') as log:
    for line in sys.stdin:
        log.write(line)
        log.flush()
        frame = json.loads(line)
        target = next((row['listener_id'] for row in frame.get('listeners', [])
                       if row.get('harness') == 'fixture'), None)
        if sent or not target:
            continue
        sent = True
        def action(message):
            return json.dumps({'op':'send_signal', 'to':target, 'message':message},
                              ensure_ascii=False).encode('utf-8')
        out = sys.stdout.buffer
        limit = 1048576
        largest_message = action('😀' * 65536)
        exact = action('Exact frame limit')
        too_large = action('😀' * 262144)
        # Align the bounded read's byte cut inside a UTF-8 scalar.
        padding = (2 - too_large.index('😀'.encode())) % 4
        for data in (largest_message, exact.ljust(limit), b' ' * padding + too_large,
                     b'{malformed', action('After rejected frames')):
            out.write(data + b'\n')
        out.flush()
"#,
    );
    let daemon = f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", peer.to_str().unwrap()),
    ]);
    f.tool(
        "cito_listen",
        json!({"about":"UI action receiver","scope":"workspace"}),
        meta,
    );
    let final_message = "After rejected frames";
    let mut frames = Vec::new();
    wait(|| {
        frames = ui_frames(&f);
        frames
            .iter()
            .filter(|frame| frame["op"] == "composer_result")
            .count()
            >= 3
    });
    let actions: Vec<_> = frames
        .iter()
        .filter(|frame| frame["op"] == "composer_result")
        .collect();
    assert_eq!(actions.len(), 3);
    let authority = f.snapshot()["hubs"][0]["action_authority"].clone();
    let listener = &f
        .rows("SELECT listener_id FROM local_listeners WHERE hub='local' AND harness='fixture'")[0]
        ["listener_id"];
    let signals = f.db("hub.sqlite").query(
        "SELECT signal_id, json_extract(CAST(data AS TEXT),'$.message') AS message FROM hub_signals ORDER BY seq", &[],
    ).unwrap();
    assert_eq!(
        signals
            .iter()
            .map(|row| &row["message"])
            .collect::<Vec<_>>(),
        [
            &json!("😀".repeat(65536)),
            &json!("Exact frame limit"),
            &json!(final_message)
        ]
    );
    for (receipt, signal) in actions.into_iter().zip(signals) {
        assert_eq!(
            *receipt,
            json!({"op":"composer_result","ok":true,"request_id":null,
            "hub":"local","signal_id":format!("local:{}", signal["signal_id"].as_str().unwrap()),
            "maintenance_warning":null,"operation":"send_signal","receipt_authority":authority,
            "target":{"hub":"local","to":listener}})
        );
    }
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["op"] == "error")
            .collect::<Vec<_>>(),
        [
            &json!({"op":"error","ok":false,"committed":false,"error_code":"RESOURCE_LIMIT","error":"Message is too large to send"}),
            &json!({"op":"error","ok":false,"committed":false,"error_code":"INVALID_INPUT","error":"Invalid companion request"}),
        ]
    );
    assert!(!f.exited(daemon));
}

#[test]
fn blocked_companion_stdout_does_not_prevent_eof_exit() {
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let _desktop = desktop_process_lock();
    let f = Fixture::new(json!({}));
    let mut child = Reap(
        f.command_builder(built_ui(), &["--daemon-stdio"])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut input = child.0.stdin.take().unwrap();
    let mut output = child.0.stdout.take().unwrap();
    // Stress the echo with an ID much larger than the daemon's usual nonce,
    // but still within the outbound frame limit.
    let marker = "blocked-eof-ack-";
    let id = format!("{marker}{}", "x".repeat(REQUEST_LIMIT / 2));
    let generation = 7;
    let ack_len = json!({"op":"reopen_ack","reopen_id":id,"ui_generation":generation})
        .to_string()
        .len()
        + 1;
    assert!(ack_len <= REQUEST_LIMIT);
    let prefix = format!("{{\"op\":\"reopen_ack\",\"reopen_id\":\"{marker}");
    let started = Instant::now();
    let budget = REOPEN_TIMEOUT * 3;
    let action = reopen_frame(&id, generation, budget);
    let writer = std::thread::spawn(move || {
        writeln!(input, "{action}")?;
        Ok::<_, std::io::Error>(input)
    });
    let deadline = Instant::now() + REOPEN_TIMEOUT;
    while !writer.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if !writer.is_finished() {
        let _ = child.0.kill();
        let _ = writer.join();
        panic!("Companion did not consume its stdin frame");
    }
    let input = writer.join().unwrap().unwrap();
    let fd = output.as_raw_fd();
    let pending = || {
        let mut available: libc::c_int = 0;
        // SAFETY: fd is the live stdout pipe and ioctl writes one c_int.
        assert_eq!(
            unsafe { libc::ioctl(fd, libc::FIONREAD, &mut available) },
            0
        );
        usize::try_from(available).unwrap()
    };
    wait_for(REOPEN_TIMEOUT, || pending() > prefix.len());
    // Identify Swift's sorted ACK prefix. This tiny read cannot make room for
    // the rest of the oversized frame; leave all remaining output undrained.
    let mut observed = vec![0; prefix.len()];
    std::io::Read::read_exact(&mut output, &mut observed).unwrap();
    assert_eq!(observed, prefix.as_bytes());
    let queued = pending();
    assert!(
        queued > 0 && queued + observed.len() < ack_len,
        "ACK was not partial"
    );
    assert!(started.elapsed() < budget, "Reopen expired before EOF");
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "Companion exited before EOF"
    );
    // Termination must not wait for the still-backpressured writer queue.
    drop(input);
    let mut status = None;
    wait_for(REOPEN_TIMEOUT, || {
        status = child.0.try_wait().unwrap();
        status.is_some()
    });
    assert!(status.unwrap().success());
    assert!(
        pending() + observed.len() < ack_len,
        "ACK completed before exit"
    );
}
