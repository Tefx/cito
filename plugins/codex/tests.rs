use super::*;
use cito_native::database::Database;
use std::fs;
use std::os::unix::fs::PermissionsExt;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("cito-codex-test-{}", random_uuid_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn request(&self, op: &str) -> Value {
        json!({"op":op,"state_dir":self.0,"env":{
            "HOME":self.0,"CITO_CODEX_HOME":self.0,"CITO_CODEX_BIN":self.0.join("queue")
        }})
    }

    fn database(&self, sql: &str) -> Database {
        let db = Database::open(&db(&self.request("discover_sessions"))).unwrap();
        db.execute(sql, &[]).unwrap();
        db
    }

    fn queue(&self, script: &str) -> PathBuf {
        let path = self.0.join("queue");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn setup_preserves_external_url_transport() {
    let f = Fixture::new();
    let config = f.0.join("config.toml");
    for original in [
        "# External transport\n[mcp_servers.cito]\nurl = 'https://example.com/mcp'\nbearer_token_env_var = 'MCP_TOKEN'\n",
        "mcp_servers = { cito = {url = 'https://example.com/mcp'} }\n",
    ] {
        fs::write(&config, original).unwrap();
        assert_eq!(handle(&f.request("setup_inspect")).unwrap()["configured"], false);
        for force in [false, true] {
            let mut req = f.request("setup_apply");
            req["force"] = json!(force);
            let failure = handle(&req).unwrap_err();
            assert!(failure.contains("external Cito MCP URL"));
            assert!(!failure.contains("example.com"));
            assert_eq!(fs::read_to_string(&config).unwrap(), original);
        }
        assert_eq!(handle(&f.request("setup_remove")).unwrap()["actions"][0]["status"], "unchanged");
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
    }
}

#[test]
fn marketplace_probe_requires_installed_enabled_mcp_then_checks_thread_state() {
    let f = Fixture::new();
    let config = f.0.join("config.toml");
    let enabled = "[plugins.\"cito@cito\"]\nenabled = true\n";
    fs::write(&config, enabled).unwrap();
    let mut req = f.request("probe");
    req["session_id"] = json!("thread");
    let probe = || handle(&req).unwrap();
    let inspect = || handle(&f.request("setup_inspect")).unwrap();
    assert_eq!(inspect()["configured"], false);
    assert_eq!(probe()["reason"], "Integration is disconnected");

    let root = f.0.join("plugins/cache/cito/cito/local");
    fs::create_dir_all(root.join(".codex-plugin")).unwrap();
    fs::write(
        root.join(".codex-plugin/plugin.json"),
        include_str!(".codex-plugin/plugin.json"),
    )
    .unwrap();
    assert_eq!(probe()["reason"], "Integration is disconnected");
    fs::write(root.join(".mcp.json"), include_str!(".mcp.json")).unwrap();
    assert_eq!(inspect()["configured"], true);
    assert_eq!(fs::read_to_string(&config).unwrap(), enabled);
    let pending = probe();
    assert_eq!(pending["status"], "transient_error");
    assert_eq!(pending["current_session_id"], "thread");

    let _db = f.database("CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER); INSERT INTO threads VALUES('thread','/repo',1)");
    let closed = probe();
    assert_eq!(closed["status"], "closed_definitive");
    assert!(closed["reason"].is_null(), "{closed}");
    for disabled in [
        enabled.replace("true", "false"),
        format!("{enabled}\n[features]\nplugins = false\n"),
        format!("{enabled}\n[plugins.\"cito@cito\".mcp_servers.cito]\nenabled = false\n"),
    ] {
        fs::write(&config, disabled).unwrap();
        assert_eq!(inspect()["configured"], false);
        assert_eq!(probe()["reason"], "Integration is disconnected");
    }
}

#[test]
fn inferred_and_explicit_threads_share_open_requirement() {
    let f = Fixture::new();
    let _db = f.database("CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER, git_branch TEXT); INSERT INTO threads VALUES('thread','/repo',1,'main')");
    for op in ["resolve_caller", "verify"] {
        for explicit in [false, true] {
            let mut req = f.request(op);
            req["cli_cmd"] = json!("unlisten");
            req["cwd"] = json!("/repo");
            if explicit {
                req["meta"]["threadId"] = json!("thread");
            }
            for require in [Value::Null, json!(true)] {
                req["require_open"] = require;
                let closed = handle(&req).unwrap();
                assert_eq!(
                    closed["error_code"],
                    if explicit {
                        "SESSION_NOT_OPEN"
                    } else {
                        "BINDING_REQUIRED"
                    },
                    "{closed}"
                );
                assert!(closed["caller"].is_null());
            }
            req["require_open"] = json!(false);
            assert_eq!(handle(&req).unwrap()["caller"]["session_id"], "thread");
        }
    }
}

#[test]
fn implicit_threads_report_all_eligible_candidates_before_binding() {
    let f = Fixture::new();
    let _db = f.database("CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER, name TEXT, title TEXT, updated_at INTEGER, source TEXT); INSERT INTO threads VALUES ('first','/repo',0,NULL,'First thread',1,'cli'),('second','/repo',0,'Second thread',NULL,2,'cli'),('third','/repo',0,NULL,NULL,NULL,'cli'),('batch','/repo',0,NULL,NULL,3,'exec'),('other','/other',0,NULL,NULL,4,'cli')");
    for op in ["resolve_caller", "verify"] {
        let mut req = f.request(op);
        req["cli_cmd"] = json!("listen");
        req["cwd"] = json!("/repo");
        req["require_open"] = json!(false);
        assert_eq!(
            handle(&req).unwrap(),
            json!({
                "ok":false,
                "error_code":"AMBIGUOUS_CALLER",
                "message":"Multiple active Codex threads share this directory; specify --session <session_id> or call from inside the target thread.",
                "candidates":[
                    {"session_id":"second","title":"Second thread","updated_at":2000},
                    {"session_id":"first","title":"First thread","updated_at":1000},
                    {"session_id":"third","title":null,"updated_at":null}
                ]
            })
        );
        req["meta"]["expected_session_id"] = json!("first");
        assert_eq!(handle(&req).unwrap()["caller"]["session_id"], "first");
        req["meta"]["expected_session_id"] = json!("missing");
        assert_eq!(handle(&req).unwrap()["error_code"], "BINDING_REQUIRED");
        req["meta"] = json!({"expected_harness":"pi"});
        let rejected = handle(&req).unwrap();
        assert_eq!(rejected["error_code"], "INVALID_INPUT");
        assert!(rejected.get("candidates").is_none());
        req["meta"] = json!({"threadId":"second"});
        assert_eq!(handle(&req).unwrap()["caller"]["session_id"], "second");
        req["meta"] = Value::Null;
        req["explicit_session_id"] = json!("first");
        assert_eq!(handle(&req).unwrap()["caller"]["session_id"], "first");
    }
}

#[test]
fn implicit_threads_never_cross_workspaces() {
    let f = Fixture::new();
    let _db = f.database("CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER, git_branch TEXT); INSERT INTO threads VALUES('thread','/repo',0,'main')");
    for op in ["resolve_caller", "verify"] {
        let mut req = f.request(op);
        req["require_open"] = json!(false);
        req["cwd"] = json!("/other");
        for cmd in [Value::Null, json!("send")] {
            req["cli_cmd"] = cmd;
            let reply = handle(&req).unwrap();
            assert_eq!(reply["error_code"], "BINDING_REQUIRED", "{reply}");
            assert!(reply["caller"].is_null());
        }
        req["meta"]["threadId"] = json!("thread");
        assert_eq!(handle(&req).unwrap()["caller"]["session_id"], "thread");
    }
}

#[test]
fn attribution_compares_both_workspace_paths_by_canonical_identity() {
    let f = Fixture::new();
    let real = f.0.join("repo");
    let alias = f.0.join("alias");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let db = f.database("CREATE TABLE threads(id TEXT, cwd TEXT, git_branch TEXT)");
    let mut req = f.request("verify");
    req["require_open"] = json!(false);
    for (recorded, requested) in [(&real, &alias), (&alias, &real)] {
        db.execute("DELETE FROM threads", &[]).unwrap();
        db.execute(
            "INSERT INTO threads VALUES(' thread ', ?, NULL)",
            &[json!(recorded)],
        )
        .unwrap();
        req["cwd"] = json!(requested);
        let caller = &handle(&req).unwrap()["caller"];
        assert_eq!(caller["session_id"], " thread ");
        assert_eq!(caller["cwd"], json!(real.canonicalize().unwrap()));
    }
    db.execute(
        "INSERT INTO threads VALUES(CAST(x'ff' AS TEXT), '/other', NULL)",
        &[],
    )
    .unwrap();
    assert!(handle(&req).unwrap_err().contains("UTF-8"));
}

#[test]
fn timestamps_order_before_menu_limit_and_use_one_revision_clock() {
    let f = Fixture::new();
    let db = f.database("CREATE TABLE threads(id TEXT, cwd TEXT, recency_at_ms INTEGER, updated_at TEXT); INSERT INTO threads VALUES('seconds','/repo',NULL,'1770000002'),('milliseconds','/repo',1770000001000,NULL)");
    for i in 0..7 {
        db.execute(
            "INSERT INTO threads VALUES(?, '/repo', 1760000000000, NULL)",
            &[json!(format!("older-{i}"))],
        )
        .unwrap();
    }
    let mut req = f.request("discover_sessions");
    req["recent_window_ms"] = json!(0);
    let rows = try_rows(&req).unwrap();
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0]["id"], "seconds");
    assert_eq!(rows[1]["id"], "milliseconds");
    let activity = || {
        let ThreadLookup::Found(row) = row_for_id(&req, "seconds").unwrap() else {
            panic!("Missing thread")
        };
        source_activity(&req, &row).unwrap()
    };
    let first = activity();
    assert_eq!(first["revision"], 1_770_000_002_000u64);
    assert_eq!(first["revision"], first["at_ms"]);
    assert_eq!(activity_at(&rows[0]), first["at_ms"].as_u64());
    db.execute(
        "UPDATE threads SET recency_at_ms=1770000002000 WHERE id='seconds'",
        &[],
    )
    .unwrap();
    assert_eq!(activity(), first);
    db.execute(
        "UPDATE threads SET recency_at_ms=NULL, updated_at='1770000003' WHERE id='seconds'",
        &[],
    )
    .unwrap();
    assert_eq!(activity()["revision"], 1_770_000_003_000u64);
}

fn append_turn(path: &Path, timestamp: &str, text: &str) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(
        file,
        "{}",
        json!({"timestamp":timestamp,"payload":{"type":"user_message","message":text}})
    )
    .unwrap();
}

fn rollout_fixture(f: &Fixture) -> (Database, PathBuf) {
    let db = f
        .database("CREATE TABLE threads(id TEXT, cwd TEXT, updated_at INTEGER, rollout_path TEXT)");
    let rollout = f.0.join("rollout.jsonl");
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',1770000000,?)",
        &[json!(rollout)],
    )
    .unwrap();
    f.queue("#!/bin/sh\nexit 0\n");
    (db, rollout)
}

fn wake(f: &Fixture, text: &str) -> Value {
    let mut req = f.request("wake");
    req["session_id"] = json!("thread");
    req["text"] = json!(text);
    req["wake"] = json!(false);
    handle(&req).unwrap()
}

fn rollout_activity(f: &Fixture) -> Value {
    let req = f.request("discover_sessions");
    let ThreadLookup::Found(row) = row_for_id(&req, "thread").unwrap() else {
        panic!("Missing thread")
    };
    source_activity(&req, &row).unwrap()
}

#[test]
fn overflow_matches_evicted_wakes_without_consuming_unrelated_turns() {
    let f = Fixture::new();
    let (db, rollout) = rollout_fixture(&f);
    for i in 0..=WAKE_EFFECT_TAIL {
        assert_eq!(
            wake(&f, &format!("wake-{i}"))["queue_confirmed"],
            true,
            "Wake {i}"
        );
    }
    append_turn(&rollout, "2026-02-02T10:00:00Z", "wake-0");
    assert_eq!(rollout_activity(&f)["kind"], "cito_effect");
    db.execute("UPDATE threads SET updated_at=1770000001", &[])
        .unwrap();
    append_turn(&rollout, "2026-02-02T10:01:00Z", "genuine work");
    append_turn(&rollout, "2026-02-02T10:02:00Z", "wake-256");
    let activity = rollout_activity(&f);
    assert_eq!(activity["kind"], "user_turn");
    assert_eq!(
        activity["at_ms"],
        parse_rfc3339_ms("2026-02-02T10:01:00Z").unwrap()
    );
    assert_eq!(rollout_activity(&f), activity);
}

#[test]
fn same_revision_wake_does_not_mask_a_new_user_turn() {
    let f = Fixture::new();
    let (db, rollout) = rollout_fixture(&f);
    append_turn(&rollout, "2026-02-02T10:00:00Z", "previous work");
    let before = rollout_activity(&f);
    assert_eq!(before["kind"], "user_turn");
    db.execute("UPDATE threads SET updated_at=1770000001", &[])
        .unwrap();
    assert_eq!(wake(&f, "notification")["queue_confirmed"], true);
    append_turn(&rollout, "2026-02-02T10:01:00Z", "new user turn");
    append_turn(&rollout, "2026-02-02T10:02:00Z", "notification");
    let user = rollout_activity(&f);
    assert_eq!(user["kind"], "user_turn");
    assert_eq!(user["revision"], 1_770_000_001_000u64);
    assert_eq!(
        user["at_ms"],
        parse_rfc3339_ms("2026-02-02T10:01:00Z").unwrap()
    );
    assert_eq!(rollout_activity(&f), user);
}

#[test]
fn confirmed_wake_shares_a_fixed_sqlite_tick_with_one_genuine_turn() {
    for (scan_first, ambiguous) in [(false, false), (false, true), (true, false)] {
        check_shared_tick(scan_first, ambiguous);
    }
}

fn check_shared_tick(scan_first: bool, ambiguous: bool) {
    let f = Fixture::new();
    let (db, rollout) = rollout_fixture(&f);
    append_turn(&rollout, "2026-02-02T10:00:00Z", "previous work");
    let before = rollout_activity(&f);
    assert_eq!(before["revision"], 1_770_000_000_000u64);
    let genuine = || append_turn(&rollout, "2026-02-02T10:01:00Z", "genuine work");
    if scan_first {
        genuine();
        assert_eq!(rollout_activity(&f), before);
    }
    let mut req = f.request("wake");
    req["session_id"] = json!("thread");
    req["wake"] = json!(false);
    for (batch, timestamp) in [
        ("first", "2026-02-02T10:02:00Z"),
        ("second", "2026-02-02T10:03:00Z"),
    ] {
        req["batch_id"] = json!(batch);
        req["text"] = json!(batch);
        assert_eq!(handle(&req).unwrap()["queue_confirmed"], true);
        if batch == "first" && !scan_first {
            genuine();
        }
        append_turn(&rollout, timestamp, batch);
        if batch == "first" && ambiguous {
            f.queue("#!/bin/sh\nexit 2\n");
            req["batch_id"] = json!("uncertain");
            req["text"] = json!("uncertain");
            let receipt = handle(&req).unwrap();
            assert_eq!(receipt["queue_written"], true);
            assert_eq!(receipt["queue_confirmed"], false);
            assert_eq!(receipt["insertion_unknown"], true);
            f.queue("#!/bin/sh\nexit 0\n");
        }
        let activity = rollout_activity(&f);
        assert_eq!(activity["kind"], "user_turn");
        assert_eq!(
            activity["revision"],
            before["revision"].as_u64().unwrap() + 1
        );
        assert_eq!(
            activity["at_ms"],
            parse_rfc3339_ms("2026-02-02T10:01:00Z").unwrap()
        );
        assert_eq!(rollout_activity(&f), activity);
    }
    // A real advance in the source clock must not collide with the logical +1.
    db.execute("UPDATE threads SET updated_at=1770000000001", &[])
        .unwrap();
    append_turn(&rollout, "2026-02-02T10:04:00Z", "later work");
    assert_eq!(
        rollout_activity(&f)["revision"],
        before["revision"].as_u64().unwrap() + 2
    );
}

#[test]
fn both_queue_transports_inherit_the_plugin_process_group() {
    let f = Fixture::new();
    let bin = f.queue("#!/bin/sh\n/bin/ps -o pgid= -p $$ > \"$HOME/$1-pgid\"\n");
    let req = f.request("wake");
    let group = Command::new("/bin/ps")
        .args(["-o", "pgid=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    assert!(group.status.success());
    let group = String::from_utf8(group.stdout).unwrap();
    assert!(!group.trim().is_empty());
    assert_eq!(submit_queue(&req, &bin, "thread", "short", false), Ok(true));
    // The fixture stops before WebSocket initialization; no server is needed
    // to observe the actual proxy subprocess and its group ownership.
    assert!(submit_queue(&req, &bin, "thread", &"x".repeat(64 * 1024), false).is_err());
    for transport in ["queue", "app-server"] {
        assert_eq!(
            fs::read_to_string(f.0.join(format!("{transport}-pgid")))
                .unwrap()
                .trim(),
            group.trim(),
            "{transport}"
        );
    }
}
