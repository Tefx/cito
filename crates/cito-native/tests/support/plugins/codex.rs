use super::*;

#[test]
fn codex_multiline_toml_and_complete_subtree_removal() {
    let f = Fixture::new(json!({}));
    let p = f.home.join(".codex/config.toml");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    let prefix="model = \"default\"\nitems = [\n  \"one\", # comment\n  \"two\",\n]\nprompt = \"\"\"\n[mcp_servers.cito.fake]\nThis is a multiline string.\n\"\"\"\nliteral = '''\n[still.not.a.table]\n'''\n";
    fs::write(&p,format!("{prefix}[mcp_servers.cito]\ncommand = \"old\"\n[mcp_servers.cito.env]\nKEEP = \"old\"\n[mcp_servers.other]\ncommand = \"other\"\n")).unwrap();
    let original = fs::read(&p).unwrap();
    let conflict = f.plugin(CODEX, json!({"op":"setup_apply"}));
    assert_eq!(conflict["actions"][0]["status"], "conflict");
    assert_eq!(fs::read(&p).unwrap(), original);
    let remove = f.plugin(CODEX, json!({"op":"setup_remove","force":true}));
    assert_eq!(remove["actions"][0]["status"], "unchanged", "{remove}");
    assert_eq!(fs::read(&p).unwrap(), original);
    assert_eq!(
        f.plugin(CODEX, json!({"op":"setup_apply","force":true}))["ok"],
        true
    );
    assert_eq!(
        f.plugin(CODEX, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert!(fs::read_to_string(&p).unwrap().contains(prefix));
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_remove"}))["ok"], true);
    let text = fs::read_to_string(&p).unwrap();
    assert!(text.contains(prefix));
    assert!(!text.contains("KEEP ="));
    assert!(text.contains("[mcp_servers.other]"));
    for command in ["cito-mcp", "/opt/cito/bin/cito-mcp"] {
        for enabled in [true, false] {
            fs::write(&p,format!("[mcp_servers.cito]\ncommand = {command:?}\nenabled = {enabled}\n[mcp_servers.cito.env]\nKEEP = \"retained\"\n")).unwrap();
            assert_eq!(
                f.plugin(CODEX, json!({"op":"setup_inspect"}))["configured"],
                enabled
            );
            assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
            assert_eq!(
                f.plugin(CODEX, json!({"op":"setup_inspect"}))["configured"],
                true
            );
            assert!(fs::read_to_string(&p)
                .unwrap()
                .contains("KEEP = \"retained\""));
            // Disconnect the legacy command itself, including disabled entries.
            fs::write(&p,format!("[mcp_servers.cito]\ncommand = {command:?}\nenabled = {enabled}\n[mcp_servers.cito.env]\nKEEP = \"retained\"\n")).unwrap();
            assert_eq!(f.plugin(CODEX, json!({"op":"setup_remove"}))["ok"], true);
            assert!(!fs::read_to_string(&p).unwrap().contains("mcp_servers"));
        }
    }
    let remote = "[mcp_servers.cito]\nurl = 'https://id.example.com/mcp'\n";
    fs::write(&p, remote).unwrap();
    let remove = f.plugin(CODEX, json!({"op":"setup_remove"}));
    assert_eq!(remove["actions"][0]["status"], "unchanged", "{remove}");
    assert_eq!(fs::read_to_string(&p).unwrap(), remote);
}

#[test]
fn codex_setup_inspect_recognizes_the_marketplace_bundle_without_rewriting_config() {
    let f = Fixture::new(json!({}));
    let home = f.home.join(".codex");
    let root = home.join("plugins/cache/cito/cito/local");
    fs::create_dir_all(root.join(".codex-plugin")).unwrap();
    let config = home.join("config.toml");
    let enabled = "[plugins.\"cito@cito\"]\nenabled = true\n";
    fs::write(&config, enabled).unwrap();
    fs::write(
        root.join(".codex-plugin/plugin.json"),
        include_str!("../../../../../plugins/codex/.codex-plugin/plugin.json"),
    )
    .unwrap();
    let inspect = || f.plugin(CODEX, json!({"op":"setup_inspect"}));
    assert_eq!(inspect()["configured"], false);
    fs::write(
        root.join(".mcp.json"),
        include_str!("../../../../../plugins/codex/.mcp.json"),
    )
    .unwrap();
    assert_eq!(inspect()["configured"], true);
    assert_eq!(fs::read_to_string(&config).unwrap(), enabled);
    fs::write(&config, format!("{enabled}\n[features]\nplugins = false\n")).unwrap();
    assert_eq!(inspect()["configured"], false);

    for direct in [
        "",
        "[mcp_servers.cito]\ncommand = 'cito-mcp'\n",
        "[mcp_servers.cito]\nurl = 'https://example.com/mcp'\n",
    ] {
        let text = format!("{enabled}[plugins.\"other@market\"]\nenabled = true\n{direct}");
        fs::write(&config, &text).unwrap();
        let remove = |dry_run| f.plugin(CODEX, json!({"op":"setup_remove","dry_run":dry_run}));
        assert_eq!(remove(true)["actions"][0]["status"], "updated");
        assert_eq!(fs::read_to_string(&config).unwrap(), text);
        assert_eq!(remove(false)["actions"][0]["status"], "updated");
        assert_eq!(inspect()["configured"], false);
        assert_eq!(remove(false)["actions"][0]["status"], "unchanged");
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.contains("[plugins.\"other@market\"]\nenabled = true"));
        assert_eq!(text.contains("[mcp_servers.cito]"), direct.contains("url"));
        assert!(root.join(".mcp.json").exists());
    }
}

#[test]
fn codex_discovery_refuses_oversized_stdout_without_slicing_sessions() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let app = spawn_codex_desktop(&f);
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER, title TEXT, git_branch TEXT)",
        &[],
    )
    .unwrap();
    // Quotes expand when serialized, even though the underlying titles fit.
    let title = "\"".repeat(74_000);
    for i in 0..8 {
        db.execute(
            "INSERT INTO threads VALUES(?, '/repo', 0, ?, NULL)",
            &[json!(format!("thread-{i}")), json!(title)],
        )
        .unwrap();
    }
    let request = json!({"op":"discover_sessions","state_dir":f.state,"env":f.env});
    let discover = || f.command(CODEX, &[], &format!("{request}\n"));
    let (ok, stdout, stderr) = discover();
    assert!(ok, "{stderr}");
    assert!(stdout.len() < 1_048_576, "{} bytes", stdout.len());
    let reply: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        reply["message"],
        "Codex discovery response exceeds its output budget"
    );
    db.execute("DELETE FROM threads WHERE id = 'thread-0'", &[])
        .unwrap();
    let (ok, stdout, stderr) = discover();
    assert!(ok, "{stderr}");
    assert!(stdout.len() < 1_048_576, "{} bytes", stdout.len());
    let reply: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(reply["sessions"].as_array().unwrap().len(), 7);
    let extra = 1_048_575 - stdout.len();
    db.execute(
        "UPDATE threads SET title = title || ? WHERE id = 'thread-1'",
        &[json!("x".repeat(extra))],
    )
    .unwrap();
    let (ok, stdout, stderr) = discover();
    assert!(ok, "{stderr}");
    assert_eq!(stdout.len(), 1_048_575);
    db.execute(
        "UPDATE threads SET title = title || 'x' WHERE id = 'thread-1'",
        &[],
    )
    .unwrap();
    let (ok, stdout, stderr) = discover();
    assert!(ok, "{stderr}");
    let reply: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        reply["message"],
        "Codex discovery response exceeds its output budget"
    );
    f.stop(app);
}

#[test]
fn codex_rollout_errors_are_isolated_and_non_utf8_lines_are_lossy() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000)").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    fs::create_dir_all(f.home.join(".codex")).unwrap();
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT)",&[]).unwrap();
    let valid = f.dir.join("valid.jsonl");
    let lossy = f.dir.join("lossy.jsonl");
    fs::write(&valid, concat!(
        "{\"timestamp\":\"2026-01-01T05:30:00.123456+05:30\",\"payload\":{\"type\":\"user_message\",\"message\":\"valid\"}}\n",
        "{\"timestamp\":\"2026-02-29T00:00:00Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"invalid date\"}}\n",
    )).unwrap();
    fs::write(&lossy,b"{\"timestamp\":\"2025-12-31T21:00:00.123-03:00\",\"payload\":{\"type\":\"user_message\",\"message\":\"bad\xffencoding\"}}\n").unwrap();
    for (sid, path, recency) in [
        ("valid", valid, 1_767_225_600u64),
        ("lossy", lossy, 1_767_225_600_000),
        ("unreadable", f.dir.clone(), 1_767_225_600_000),
    ] {
        db.execute(
            "INSERT INTO threads VALUES(?,'/repo',0,?,?)",
            &[json!(sid), json!(recency), json!(path)],
        )
        .unwrap();
    }
    let response = f.plugin(CODEX, json!({"op":"discover_sessions"}));
    assert_eq!(response["ok"], true, "{response}");
    let rows = response["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for sid in ["valid", "lossy"] {
        let row = rows.iter().find(|row| row["session_id"] == sid).unwrap();
        assert_eq!(row["activity"]["kind"], "user_turn");
        assert_eq!(row["activity"]["at_ms"], 1_767_225_600_123u64);
        assert_eq!(row["updated_at_ms"], 1_767_225_600_000u64);
    }
    assert!(rows
        .iter()
        .find(|row| row["session_id"] == "unreadable")
        .unwrap()["activity"]
        .is_null());
    f.stop(process);
}
#[test]
fn codex_setup_redacts_invalid_toml_source() {
    let f = Fixture::new(json!({}));
    let config = f.home.join(".codex/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "credential = 'secret-value' unexpected\n").unwrap();
    let rejected = f.plugin(CODEX, json!({"op":"setup_inspect"}));
    assert_eq!(rejected["ok"], false, "{rejected}");
    assert!(!rejected.to_string().contains("secret-value"), "{rejected}");
    fs::write(&config, "").unwrap();
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
}

#[test]
fn codex_checkpoint_migrates_and_consumes_each_effect_once() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT)", &[]).unwrap();
    let rollout = f.dir.join("rollout.jsonl");
    let event = |timestamp| {
        format!(
            "{}\n",
            json!({"timestamp":timestamp,"payload":{"type":"user_message","message":"Identical text"}})
        )
    };
    fs::write(&rollout, event("2026-01-01T00:00:00.000Z")).unwrap();
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',0,1770000000000,?)",
        &[json!(rollout)],
    )
    .unwrap();
    let checkpoint = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"thread")));
    fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    let effects = json!([format!("{:x}", Sha256::digest(b"Identical text"))]);
    // Legacy state migrates on the next successful atomic publication.
    fs::write(&checkpoint, json!({"effects":effects}).to_string()).unwrap();
    fs::write(checkpoint.with_extension("source.json"), "{}").unwrap();
    f.env.insert(
        "CITO_CODEX_BIN".into(),
        f.dir.join("queue").display().to_string(),
    );
    let discover = || {
        let response = f.plugin(CODEX, json!({"op":"discover_sessions"}));
        assert_eq!(response["ok"], true, "{response}");
        response["sessions"][0]["activity"].clone()
    };
    assert_eq!(discover()["kind"], "cito_effect");
    let saved: Value = read_json(&checkpoint);
    assert_eq!(saved["effects"], json!([]));
    assert_eq!(
        saved["cursor"]["offset"],
        fs::metadata(&rollout).unwrap().len()
    );
    let inode = fs::metadata(&checkpoint).unwrap().ino();
    assert_eq!(
        discover()["kind"],
        "cito_effect",
        "Consumed effects must not replay"
    );
    assert_eq!(
        fs::metadata(&checkpoint).unwrap().ino(),
        inode,
        "No-op scan must not rewrite checkpoint"
    );
    // Each invocation restarts the provider; an identical genuine user message
    // after the consumed wake must receive user attribution.
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    write!(file, "{}", event("2026-01-01T00:01:00.000Z")).unwrap();
    let user = discover();
    assert_eq!(user["kind"], "user_turn");
    assert_eq!(user["at_ms"], 1_767_225_660_000u64);
    assert_eq!(discover(), user);
    let queue = f.dir.join("queue");
    script(&queue, "#!/bin/sh\nexit 0\n");
    let wake = |batch| {
        f.plugin(
            CODEX,
            json!({"op":"wake","session_id":"thread","batch_id":batch,"text":batch,"wake":false}),
        )
    };
    assert_eq!(wake("notification")["queue_confirmed"], true);
    write!(file, "{}", event("2026-01-01T00:02:00.000Z")).unwrap();
    writeln!(file, "{}", json!({"timestamp":"2026-01-01T00:03:00Z","payload":{"type":"user_message","message":"notification"}})).unwrap();
    let advanced = discover();
    assert_eq!(advanced["kind"], "user_turn");
    assert_eq!(advanced["at_ms"], 1_767_225_720_000u64);
    assert_eq!(advanced["revision"], user["revision"].as_u64().unwrap() + 1);
    assert_eq!(discover(), advanced);
    // A fresh provider may scan the next turn before the queue receipt. The
    // following lost receipt cannot revoke a confirmation at this tick.
    write!(file, "{}", event("2026-01-01T00:06:00.000Z")).unwrap();
    assert_eq!(discover(), advanced);
    assert_eq!(wake("confirmed")["queue_confirmed"], true);
    writeln!(file, "{}", json!({"timestamp":"2026-01-01T00:07:00Z","payload":{"type":"user_message","message":"confirmed"}})).unwrap();
    script(&queue, "#!/bin/sh\nexit 2\n");
    let ambiguous = wake("unknown");
    assert_eq!(ambiguous["queue_written"], true);
    assert_eq!(ambiguous["queue_confirmed"], false);
    assert_eq!(ambiguous["insertion_unknown"], true);
    let published = discover();
    assert_eq!(published["kind"], "user_turn");
    assert_eq!(published["revision"], 1_770_000_000_002u64);
    assert_eq!(published["at_ms"], 1_767_225_960_000u64);
    assert_eq!(discover(), published);
    script(&queue, "#!/bin/sh\nexit 0\n");
    assert_eq!(wake("echo")["queue_confirmed"], true);
    writeln!(file, "{}", json!({"timestamp":"2026-01-01T00:08:00Z","payload":{"type":"user_message","message":"echo"}})).unwrap();
    assert_eq!(discover(), published);
    f.stop(process);
}

#[test]
fn codex_rollout_catches_up_after_unscanned_wake_eviction() {
    use sha2::{Digest, Sha256};
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT,cwd TEXT,recency_at_ms INTEGER,rollout_path TEXT)",
        &[],
    )
    .unwrap();
    let rollout = f.dir.join("rollout.jsonl");
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',1,?)",
        &[json!(rollout)],
    )
    .unwrap();
    let mut file = fs::File::create(&rollout).unwrap();
    let event = |text: &str| json!({"timestamp":"2026-01-01T00:00:00Z","payload":{"type":"user_message","message":text}});
    // A full persisted window followed by a real queue insertion crosses the cap.
    let effects: Vec<_> = (0..256)
        .map(|i| format!("{:x}", Sha256::digest(format!("wake-{i}"))))
        .collect();
    let checkpoint = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"thread")));
    fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    fs::write(&checkpoint, json!({"effects":effects}).to_string()).unwrap();
    let queue = f.dir.join("queue");
    script(&queue, "#!/bin/sh\nexit 0\n");
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let sent = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"wake-256","checkpoint_only":true}),
    );
    assert_eq!(sent["queue_confirmed"], true, "{sent}");
    assert_eq!(
        read_json(&checkpoint)["effects"].as_array().unwrap().len(),
        256
    );
    let activity =
        || f.plugin(CODEX, json!({"op":"discover_sessions"}))["sessions"][0]["activity"].clone();
    writeln!(file, "{}", event("wake-0")).unwrap();
    assert_eq!(activity()["kind"], "cito_effect");
    for i in 1..=256 {
        writeln!(file, "{}", event(&format!("wake-{i}"))).unwrap();
    }
    assert_eq!(activity()["kind"], "cito_effect");
    writeln!(file, "{}", event("wake-0")).unwrap();
    assert_eq!(activity()["kind"], "user_turn");
}

#[test]
fn codex_activity_is_durable_unbounded_and_wal_errors_reach_probe() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let home = f.dir.join("source #?%");
    fs::create_dir_all(&home).unwrap();
    f.env.insert(
        "CITO_CODEX_HOME".into(),
        home.to_string_lossy().into_owned(),
    );
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let source = f.dir.join("source.sqlite");
    let db = cito_native::database::Database::open(&source).unwrap();
    db.execute("PRAGMA journal_mode=WAL; CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT); PRAGMA wal_checkpoint(TRUNCATE)",&[]).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let rollout = f.dir.join("rollout.jsonl ");
    fs::write(&rollout,"{\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"User work\"}}\n").unwrap();
    for i in 0..12 {
        db.execute(
            "INSERT INTO threads VALUES(?,'/repo',0,?,NULL)",
            &[json!(format!("recent-{i}")), json!(now + i)],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',0,?,?)",
        &[json!(now), json!(rollout)],
    )
    .unwrap();
    let path = home.join("state_5.sqlite");
    fs::copy(&source, &path).unwrap();
    fs::copy(
        source.with_extension("sqlite-wal"),
        path.with_extension("sqlite-wal"),
    )
    .unwrap();
    assert!(!path.with_extension("sqlite-shm").exists());
    let discover = |f: &Fixture| f.plugin(CODEX, json!({"op":"discover_sessions"}));
    let first = discover(&f);
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["sessions"].as_array().unwrap().len(), 13);
    let activity = |v: &Value| {
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["session_id"] == "thread")
            .unwrap()["activity"]
            .clone()
    };
    let before = activity(&first);
    assert_eq!(before["kind"], "user_turn");
    assert_eq!(before["at_ms"], 1_767_225_600_000u64);
    let checkpoints = || {
        use std::os::unix::fs::MetadataExt;
        let mut rows: Vec<_> = fs::read_dir(f.state.join("activity/codex"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .map(|entry| {
                let m = entry.metadata().unwrap();
                (entry.path(), m.ino(), m.mtime(), m.mtime_nsec())
            })
            .collect();
        rows.sort();
        rows
    };
    let unchanged = checkpoints();
    assert!(!unchanged.is_empty());
    assert_eq!(
        activity(&discover(&f)),
        before,
        "Provider restarts and refreshes preserve source revisions"
    );
    assert_eq!(
        checkpoints(),
        unchanged,
        "No-op discovery must not rewrite source checkpoints or change their mtimes"
    );
    let binary = f.dir.join("queue");
    script(&binary, "#!/bin/sh\nexit 0\n");
    f.env.insert(
        "CITO_CODEX_BIN".into(),
        binary.to_string_lossy().into_owned(),
    );
    let wake = "Cito · Incoming work";
    let queued = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":wake,"checkpoint_only":true}),
    );
    assert_eq!(queued["queue_written"], true, "{queued}");
    use std::io::Write;
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:01:00.000Z","payload":{"type":"user_message","message":wake}})).unwrap();
    assert_eq!(
        activity(&discover(&f)),
        before,
        "Cito effects cannot renew qualifying user activity"
    );
    drop(file);
    let target = cito_native::database::Database::open(&path).unwrap();
    target
        .execute(
            "UPDATE threads SET recency_at_ms=? WHERE id='thread'",
            &[json!(now + 1)],
        )
        .unwrap();
    assert_eq!(
        activity(&discover(&f)),
        before,
        "A newer DB row cannot requalify an old rollout turn"
    );
    let replacement = rollout.with_extension("replacement");
    fs::copy(&rollout, &replacement).unwrap();
    fs::rename(&replacement, &rollout).unwrap();
    assert_eq!(
        activity(&discover(&f)),
        before,
        "Rotated rollout must preserve consumed wake attribution"
    );
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:02:00.000Z","payload":{"type":"user_message","message":wake}})).unwrap();
    // Tool output after a user turn can exceed a fixed tail slice. It must not
    // hide the qualifying turn or become new activity on subsequent refreshes.
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:03:00.000Z","payload":{"type":"tool_output","text":"x".repeat(300_000)}})).unwrap();
    let after = activity(&discover(&f));
    assert!(after["revision"].as_u64() > before["revision"].as_u64());
    assert_eq!(after["at_ms"], 1_767_225_720_000u64);
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:04:00.000Z","payload":{"type":"user_message","message":"Another genuine turn"}})).unwrap();
    assert_eq!(
        activity(&discover(&f)),
        after,
        "Rollout alone cannot advance the durable DB revision"
    );
    target
        .execute(
            "UPDATE threads SET recency_at_ms=? WHERE id='thread'",
            &[json!(now + 2)],
        )
        .unwrap();
    let after = activity(&discover(&f));
    assert_eq!(after["revision"], now + 2);
    assert_eq!(after["at_ms"], 1_767_225_840_000u64);
    target
        .execute(
            "UPDATE threads SET recency_at_ms=? WHERE id='thread'",
            &[json!(now - 10)],
        )
        .unwrap();
    assert_eq!(
        activity(&discover(&f))["revision"],
        after["revision"],
        "Durable source high-water revisions cannot regress after a provider timestamp rollback"
    );
    assert_eq!(activity(&discover(&f))["at_ms"], after["at_ms"]);
    drop(file);
    target
        .execute("UPDATE threads SET archived=1 WHERE id='thread'", &[])
        .unwrap();
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"thread"}))["status"],
        "closed_definitive"
    );
    target.execute("ALTER TABLE threads RENAME TO saved_threads; CREATE VIEW threads AS SELECT id,cwd,missing_function(archived) AS archived FROM saved_threads",&[]).unwrap();
    let rejected = f.plugin(CODEX, json!({"op":"probe","session_id":"thread"}));
    assert_eq!(
        rejected["ok"], false,
        "An archived lookup error cannot become alive: {rejected}"
    );
    assert!(rejected["status"].is_null());
    let text = rejected.to_string();
    assert!(!text.contains("missing_function") && !text.contains("SQLite"));
}
#[test]
fn codex_no_rollout_effect_is_delivery_bound_and_new_user_revision_recovers() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let source =
        cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    source
        .execute(
            "CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER)",
            &[],
        )
        .unwrap();
    let now = cito_native::plugins::now_ms();
    source
        .execute(
            "INSERT INTO threads VALUES('thread','/repo',0,?)",
            &[json!(now)],
        )
        .unwrap();
    // A live, fixture-owned process stands in for the provider.
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let app = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(app, false).contains("ready"));
    let activity = |f: &Fixture| {
        f.plugin(
            CODEX,
            json!({"op":"discover_sessions","endpoint_pid":f.pid(app)}),
        )["sessions"][0]["activity"]
            .clone()
    };
    f.env.insert(
        "CITO_CODEX_BIN".into(),
        f.dir.join("missing").display().to_string(),
    );
    let failed = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true}),
    );
    assert_eq!(failed["outcome"], "driver_unavailable", "{failed}");
    assert_eq!(activity(&f)["kind"], "unknown");
    let binary = f.dir.join("queue");
    script(&binary, "#!/bin/sh\nexit 0\n");
    f.env
        .insert("CITO_CODEX_BIN".into(), binary.display().to_string());
    let sent = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true}),
    );
    assert_eq!(sent["queue_confirmed"], true, "{sent}");
    let repeated = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true}),
    );
    assert_eq!(repeated["queue_confirmed"], true, "{repeated}");
    let ledger = fs::read_dir(f.state.join("activity/codex"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let ledger: Value = read_json(ledger);
    assert_eq!(
        ledger["effects"].as_array().unwrap().len(),
        2,
        "Two distinct insertions with identical text retain two effects"
    );
    let effect = activity(&f);
    assert_eq!(effect["kind"], "cito_effect");
    assert_eq!(activity(&f), effect, "Refresh cannot invent activity");
    source
        .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 1)])
        .unwrap();
    let user = activity(&f);
    assert_eq!(user["kind"], "user_turn", "{user}");
    assert_eq!(user["revision"], now + 1);
    assert_eq!(activity(&f), user);
    // Fail attribution after insertion, rather than preventing the new in-flight
    // guard from being established before the queue command starts.
    script(
        &binary,
        "#!/bin/sh\nrm -rf \"$CITO_STATE_DIR/activity\"\nprintf broken > \"$CITO_STATE_DIR/activity\"\nexit 0\n",
    );
    let confirmed = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Another wake","checkpoint_only":true}),
    );
    assert_eq!(confirmed["queue_written"], true, "{confirmed}");
    assert_eq!(confirmed["queue_confirmed"], true, "{confirmed}");
    assert!(confirmed["reason"]
        .as_str()
        .unwrap()
        .contains("attribution"));
    script(
        &binary,
        "#!/bin/sh\ntouch \"$TMPDIR/queue-called\"\nexit 0\n",
    );
    let unguarded = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Unguarded wake","checkpoint_only":true}),
    );
    assert_eq!(unguarded["queue_written"], false, "{unguarded}");
    assert!(
        !f.dir.join("queue-called").exists(),
        "A wake must establish its guard before insertion"
    );
}
#[test]
fn codex_inflight_wake_defers_source_checkpoint_until_delivery_settles() {
    let _discovery = discovery_serial();
    for (with_rollout, prior_effect, deliver, interrupted) in [
        (false, false, true, false),
        (false, true, true, false),
        (true, false, true, false),
        (false, false, false, false),
        (true, false, false, false),
        (true, false, true, true),
        (false, true, true, true),
    ] {
        let mut f = Fixture::new(json!({}));
        let source =
            cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
        source.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT)", &[]).unwrap();
        let now = cito_native::plugins::now_ms();
        let rollout = f.dir.join("rollout.jsonl");
        fs::write(&rollout, "{\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"Previous user turn\"}}\n").unwrap();
        source
            .execute(
                "INSERT INTO threads VALUES('thread','/repo',0,?,?)",
                &[
                    json!(now),
                    if with_rollout {
                        json!(rollout)
                    } else {
                        Value::Null
                    },
                ],
            )
            .unwrap();
        let app = f.dir.join("codex.mjs");
        fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
        let app = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
        wait(|| f.output(app, false).contains("ready"));
        // Seed an older fallback attribution so the race covers both unknown
        // fallback activity and a previously recovered user_turn.
        let binary = f.dir.join("queue");
        script(&binary, "#!/bin/sh\nexit 0\n");
        f.env
            .insert("CITO_CODEX_BIN".into(), binary.display().to_string());
        if prior_effect {
            let seed = f.plugin(CODEX, json!({"op":"wake","session_id":"thread","text":"Earlier wake","checkpoint_only":true}));
            assert_eq!(seed["queue_confirmed"], true, "{seed}");
        }
        source
            .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 1)])
            .unwrap();
        let discover = |f: &Fixture| {
            let response = f.plugin(
                CODEX,
                json!({"op":"discover_sessions","endpoint_pid":f.pid(app)}),
            );
            assert_eq!(response["ok"], true, "{response}");
            response["sessions"][0]["activity"].clone()
        };
        let before = discover(&f);
        assert_eq!(
            before["kind"],
            if with_rollout || prior_effect {
                "user_turn"
            } else {
                "unknown"
            }
        );
        let cursor = fs::read_dir(f.state.join("activity/codex"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        let checkpoint: Value = read_json(&cursor);
        let marker = f.dir.join("published");
        let release = f.dir.join("release");
        script(
            &binary,
            r#"#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys, time
root = pathlib.Path(os.environ["TMPDIR"])
if os.environ["DELIVER"] == "1":
    with sqlite3.connect(pathlib.Path(os.environ["HOME"]) / ".codex/state_5.sqlite") as db:
        db.execute("UPDATE threads SET recency_at_ms=?", (int(os.environ["WAKE_REVISION"]),))
    if os.environ["WITH_ROLLOUT"] == "1":
        with (root / "rollout.jsonl").open("a") as file:
            file.write(json.dumps({"timestamp":"2026-01-01T00:01:00.000Z", "payload":{"type":"user_message", "message":sys.argv[-1]}}) + "\n")
            file.write(json.dumps({"timestamp":"2026-01-01T00:01:00.001Z", "payload":{"type":"message", "role":"user", "content":[{"text":sys.argv[-1]}]}}) + "\n")
(root / "published").touch()
deadline = time.monotonic() + 8
while not (root / "release").exists():
    if time.monotonic() >= deadline:
        sys.exit(2)
    time.sleep(0.01)
(root / "finished").touch()
sys.exit(0 if os.environ["DELIVER"] == "1" else 1)
"#,
        );
        f.env
            .insert("DELIVER".into(), if deliver { "1" } else { "0" }.into());
        f.env.insert(
            "WITH_ROLLOUT".into(),
            if with_rollout { "1" } else { "0" }.into(),
        );
        f.env.insert("WAKE_REVISION".into(), (now + 2).to_string());
        let wake = f.spawn(CODEX, &[], &[]);
        f.send(wake, json!({"op":"wake","session_id":"thread","text":"Cito wake","checkpoint_only":true,"state_dir":f.state,"env":f.env}));
        f.eof(wake);
        wait(|| {
            assert!(!f.exited(wake), "{}", f.output(wake, true));
            marker.exists()
        });
        assert!(!release.exists());
        let inflight = discover(&f);
        assert_eq!(inflight["kind"], "cito_effect", "{inflight}");
        assert_eq!(
            inflight["revision"],
            if deliver { now + 2 } else { now + 1 }
        );
        let inflight_ledger: Value = read_json(&cursor);
        assert_eq!(
            inflight_ledger["cursor"], checkpoint["cursor"],
            "In-flight discovery must not checkpoint a queue record"
        );
        assert!(
            inflight_ledger["effects"]
                .as_array()
                .is_some_and(|effects| !effects.is_empty()),
            "Pending attribution must precede the queue effect"
        );
        assert!(
            !f.exited(wake),
            "Discovery must run before queue completion"
        );
        assert!(f.frames(wake).is_empty());
        if interrupted {
            // The queue has published both carriers, while its caller loses the insertion receipt.
            f.signal(wake, libc::SIGKILL);
            fs::write(&release, "").unwrap();
            wait(|| f.exited(wake));
            wait(|| f.dir.join("finished").exists());
            assert!(f.frames(wake).is_empty());
            let recovered = discover(&f);
            if with_rollout {
                assert_eq!(recovered["kind"], "user_turn");
                assert_eq!(recovered["at_ms"], before["at_ms"], "An insertion with no receipt remains attributable to Cito across both carriers");
            } else {
                assert_eq!(recovered["kind"], "cito_effect");
                source
                    .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 3)])
                    .unwrap();
                assert_eq!(discover(&f)["kind"], "user_turn");
            }
            continue;
        }
        fs::write(&release, "").unwrap();
        wait(|| f.exited(wake));
        f.stop(wake);
        let response = f.frames(wake).pop().unwrap();
        if deliver {
            assert_eq!(response["queue_confirmed"], true, "{response}");
            let settled = discover(&f);
            if with_rollout {
                assert_eq!(settled["kind"], "user_turn");
                assert_eq!(
                    settled["at_ms"], before["at_ms"],
                    "Wake cannot become a new user turn"
                );
            } else {
                assert_eq!(settled["kind"], "cito_effect", "{settled}");
            }
        } else {
            assert_eq!(response["queue_written"], false, "{response}");
            assert_eq!(
                discover(&f),
                before,
                "Failed delivery must release the guard without adding an effect"
            );
            let ledger = cursor.clone();
            if ledger.exists() {
                let ledger: Value = read_json(ledger);
                assert!(ledger["effects"].as_array().is_none_or(Vec::is_empty));
                assert!(ledger["fallback"].is_null());
            }
        }
        source
            .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 3)])
            .unwrap();
        if with_rollout {
            use std::io::Write;
            let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
            writeln!(file, "{}", json!({"timestamp":"2026-01-01T00:02:00.000Z","payload":{"type":"user_message","message":"Next genuine user turn"}})).unwrap();
        }
        let user = discover(&f);
        assert_eq!(
            user["kind"],
            if deliver || with_rollout {
                "user_turn"
            } else {
                "unknown"
            }
        );
        assert_eq!(user["revision"], now + 3);
        if with_rollout {
            assert_eq!(user["at_ms"], 1_767_225_720_000u64);
        }
        assert_eq!(
            discover(&f),
            user,
            "Repeated discovery must preserve settled attribution"
        );
    }
}
#[test]
fn codex_metadata_validation_and_sqlite_thread_projection() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    for meta in [
        json!({"openai/threadId":"thread-a"}),
        json!({"threadId":"thread-a"}),
        json!({"codexThreadId":"thread-a"}),
    ] {
        assert_eq!(
            f.plugin(
                CODEX,
                json!({"op":"resolve_caller","meta":meta,"cwd":"/repo","require_open":false})
            )["caller"]["session_id"],
            "thread-a"
        );
    }
    for headers in [
        json!({"x-codex-turn-metadata":"{\"thread_id\":\"thread-a\"}"}),
        json!({"x-codex-turn-metadata":{"session_id":"thread-a"}}),
    ] {
        assert_eq!(
            f.plugin(
                CODEX,
                json!({"op":"resolve_caller","headers":headers,"require_open":false})
            )["caller"]["session_id"],
            "thread-a"
        );
    }
    for meta in [
        json!({"codexThreadId":"a","openai/threadId":"b"}),
        json!({"codexThreadId":"a","pi_pid":123}),
        json!({"endpoint_pid":1,"caller_pid":2}),
    ] {
        assert_eq!(
            f.plugin(CODEX, json!({"op":"resolve_caller","meta":meta}))["error_code"],
            "INVALID_INPUT"
        );
    }
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE metadata(key TEXT)", &[]).unwrap();
    let absent_table = f.plugin(
        CODEX,
        json!({"op":"resolve_caller","meta":{"threadId":"schema-pending"},"cwd":"/repo","require_open":false}),
    );
    assert_eq!(
        absent_table["caller"]["session_id"], "schema-pending",
        "An absent threads table is not a database IO failure: {absent_table}"
    );
    db.execute("CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER, recency_at_ms INTEGER, title TEXT, git_branch TEXT, git_origin_url TEXT); INSERT INTO threads VALUES('active','/repo',0,200,'Active work','main','git@example.com:acme/service.git'),('archived','/repo',1,300,'Archived','old','https://example.com/acme/service.git')",&[]).unwrap();
    let mut inferred = json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"});
    let closed = f.plugin(CODEX, inferred.clone());
    assert_eq!(closed["error_code"], "BINDING_REQUIRED", "{closed}");
    inferred["require_open"] = json!(false);
    let result = f.plugin(CODEX, inferred.clone());
    assert_eq!(result["caller"]["session_id"], "active");
    assert_eq!(result["caller"]["repo"], "acme/service");
    assert_eq!(result["caller"]["branch"], "main");
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","meta":{"threadId":"archived"},"require_open":true})
        )["error_code"],
        "SESSION_NOT_OPEN"
    );
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","meta":{"threadId":"archived"},"require_open":false})
        )["caller"]["session_id"],
        "archived"
    );
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"archived"}))["status"],
        "closed_definitive"
    );
    // A signed interpreter running a user-space CLI script exercises process
    // discovery without launching a desktop app or touching host services.
    let cli = f.dir.join("codex.js");
    fs::write(
        &cli,
        "console.log(JSON.stringify({op:'ready'})); setInterval(()=>{},1000);",
    )
    .unwrap();
    let noninteractive = spawn_interactive(
        &f,
        "node",
        &[cli.to_str().unwrap(), "--config", "model=sample", "exec"],
        &[],
    );
    wait(|| f.frames_for(noninteractive, "ready").next().is_some());
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"discover_sessions","endpoint_pid":f.pid(noninteractive)})
        )["sessions"],
        json!([])
    );
    let git = f.dir.join("tools/git");
    script(&git, "#!/bin/sh\necho git >> \"$HOME/git-calls\"\nexit 1\n");
    f.env.insert(
        "PATH".into(),
        format!("{}:{}", git.parent().unwrap().display(), f.env["PATH"]),
    );
    let failed_process = f.plugin(
        CODEX,
        json!({"op":"discover_sessions","endpoint_pid":i32::MAX}),
    );
    assert_eq!(
        failed_process["ok"], false,
        "Process inspection errors must not look empty: {failed_process}"
    );
    assert!(failed_process["sessions"].is_null());
    let discover = || f.plugin(CODEX, json!({"op":"discover_sessions"}));
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
    let resolve = |op, sid, require_open| {
        f.plugin(
            CODEX,
            json!({"op":op,"meta":{"threadId":sid},"require_open":require_open}),
        )
    };
    let probe = |sid| f.plugin(CODEX, json!({"op":"probe","session_id":sid}));
    // A noninteractive CLI cannot keep an eligible thread alive, but
    // identity-only lookup still works.
    assert_eq!(probe("active")["status"], "closed_definitive");
    assert_eq!(
        resolve("resolve_caller", "active", true)["error_code"],
        "SESSION_NOT_OPEN"
    );
    assert_eq!(resolve("resolve_caller", "active", false)["ok"], true);
    f.stop(noninteractive);
    let process = spawn_interactive(
        &f,
        "node",
        &[cli.to_str().unwrap(), "resume", "active", "exec"],
        &[],
    );
    wait(|| f.frames_for(process, "ready").next().is_some());
    let forwarded = f.plugin(
        CODEX,
        json!({"op":"probe","session_id":"active","_meta":{"_stdio":{"endpoint_pid":i32::MAX}}}),
    );
    assert_eq!(forwarded["status"], "alive", "{forwarded}");
    assert_eq!(resolve("verify", "active", true)["ok"], true);
    inferred.as_object_mut().unwrap().remove("require_open");
    let open = f.plugin(CODEX, inferred);
    assert_eq!(open["caller"]["session_id"], "active", "{open}");
    assert_eq!(
        resolve("verify", "archived", true)["error_code"],
        "SESSION_NOT_OPEN"
    );
    assert_eq!(probe("archived")["status"], "closed_definitive");
    db.execute("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE", &[])
        .unwrap();
    let started = std::time::Instant::now();
    let locked = discover();
    let locked_probe = probe("active");
    assert_eq!(locked_probe["ok"], true, "{locked_probe}");
    assert_eq!(locked_probe["status"], "transient_error", "{locked_probe}");
    for request in [
        json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"}),
        json!({"op":"resolve_caller","meta":{"threadId":"active"},"cwd":"/repo"}),
    ] {
        let failed = f.plugin(CODEX, request);
        assert_eq!(
            failed["ok"], false,
            "A locked database must not fabricate a caller: {failed}"
        );
        assert!(failed["caller"].is_null());
    }
    db.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(
        locked["ok"], false,
        "A locked database must not look empty: {locked}"
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(900));
    // One read-only connection observes a coherent committed WAL snapshot while
    // a separate writer keeps an uncommitted transaction open.
    db.execute("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE; UPDATE threads SET title='Uncommitted' WHERE id='active'",&[]).unwrap();
    let started = std::time::Instant::now();
    let wal = discover();
    let elapsed = started.elapsed();
    db.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(wal["sessions"][0]["title"], "Active work");
    assert!(
        elapsed < std::time::Duration::from_millis(1500),
        "{elapsed:?}"
    );
    // Older schemas omit the optional source columns.
    assert_eq!(discover()["sessions"][0]["session_id"], "active");
    db.execute(
        "ALTER TABLE threads ADD COLUMN thread_source TEXT; ALTER TABLE threads ADD COLUMN source TEXT",
        &[],
    )
    .unwrap();
    db.transaction(|c| {
        for i in 0..35 {
            let (thread_source, source) = if i % 2 == 0 {
                (json!("subagent"), Value::Null)
            } else {
                (json!("user"), json!("{\"subagent\":true}"))
            };
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms,title,thread_source,source) VALUES(?, '/repo', 0, ?, 'Subagent', ?, ?)", &[json!(format!("subagent-{i}")),json!(1000+i),thread_source,source])?;
        }
        c.execute("INSERT INTO threads(id,cwd,archived,source) VALUES('batch','/repo',0,'exec'),('agent','/repo',0,'subagent')", &[])?;
        for i in 0..8 {
            let (id, cwd) = if i % 2 == 0 { (json!("\u{a0}\u{2009}\u{2028}"), json!("/repo")) } else { (json!(format!("blank-{i}")), json!("\u{85}\u{3000}\u{2003}")) };
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms) VALUES(?, ?, 0, 2001)", &[id,cwd])?;
        }
        for (id, cwd) in [(Value::Null,json!("/repo")),(json!(""),json!("/repo")),(json!("missing-cwd"),Value::Null),(json!("empty-cwd"),json!("")),(json!(" \t"),json!("/repo")),(json!("blank-cwd"),json!(" \n"))] {
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms) VALUES(?, ?, 0, 2000)", &[id,cwd])?;
        }
        Ok(())
    }).unwrap();
    // Eligibility must precede the Menu slice: 35 newer subagents and invalid rows
    // cannot hide the older user thread, whose source columns are both NULL.
    let discovered = discover();
    assert_eq!(discovered["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(discovered["sessions"][0]["session_id"], "active");
    assert_eq!(discovered["sessions"][0]["title"], "Active work");
    assert_eq!(discovered["sessions"][0]["branch"], "main");
    assert_eq!(discovered["sessions"][0]["repo"], "acme/service");
    assert!(
        !f.home.join("git-calls").exists(),
        "SQLite metadata must bypass git"
    );
    for sid in ["batch", "agent", "subagent-0", "subagent-1", "missing"] {
        for (op, require_open) in [("resolve_caller", true), ("verify", false)] {
            let refused = resolve(op, sid, require_open);
            assert_eq!(
                refused["error_code"], "SESSION_NOT_OPEN",
                "{sid}: {refused}"
            );
            assert!(refused["caller"].is_null(), "{sid}: {refused}");
        }
        let status = probe(sid);
        assert_eq!(status["status"], "closed_definitive", "{sid}: {status}");
    }
    db.execute("UPDATE threads SET thread_source='' WHERE id='active'", &[])
        .unwrap();
    assert_eq!(discover()["sessions"][0]["session_id"], "active");
    db.transaction(|c| {
        for i in 0..40 {
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms,title,thread_source,source) VALUES(?, '/other', 0, ?, 'User', 'user', 'cli')", &[json!(format!("user-{i}")),json!(3000+i)])?;
        }
        Ok(())
    }).unwrap();
    let discovered = f.plugin(CODEX, json!({"op":"discover_sessions"}));
    let sessions = discovered["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 8);
    assert_eq!(sessions[0]["session_id"], "user-39");
    // Implicit caller resolution remains unbounded and can address older threads.
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"})
        )["caller"]["session_id"],
        "active"
    );
    // Explicit metadata lookup remains available as well.
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","meta":{"threadId":"active"}})
        )["caller"]["session_id"],
        "active"
    );
    db.execute("UPDATE threads SET archived=1 WHERE id='active'", &[])
        .unwrap();
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"active"}))["status"],
        "closed_definitive"
    );
    drop(db);
    fs::remove_file(f.home.join(".codex/state_5.sqlite")).unwrap();
    assert_eq!(discover()["sessions"], json!([]));
    assert_eq!(probe("active")["status"], "transient_error");
    assert_eq!(
        resolve("resolve_caller", "active", true)["error_code"],
        "BINDING_REQUIRED"
    );
    fs::write(f.home.join(".codex/state_5.sqlite"), "not a database").unwrap();
    assert_eq!(
        discover()["ok"],
        false,
        "Real IO/format errors must reach the discovery cache owner"
    );
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"active"}))["ok"],
        false,
        "Structural database errors cannot fabricate liveness"
    );
    for request in [
        json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"}),
        json!({"op":"resolve_caller","meta":{"threadId":"active"},"cwd":"/repo"}),
    ] {
        let failed = f.plugin(CODEX, request);
        assert_eq!(
            failed["ok"], false,
            "Corruption must not fall back to caller metadata: {failed}"
        );
        assert!(failed["caller"].is_null());
    }
    f.stop(process);
}
fn spawn_codex_desktop(f: &Fixture) -> usize {
    spawn_named_cat(
        f,
        f.dir
            .join("Codex.app/Contents/MacOS/Codex")
            .to_str()
            .unwrap(),
    )
}

#[test]
fn codex_terminal_discovery_resolution_and_desktop_coexistence() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT, cwd TEXT, source TEXT, recency_at_ms INTEGER, archived INTEGER DEFAULT 0);
         INSERT INTO threads VALUES('terminal','/repo','cli',1,0),('desktop','/repo','vscode',2,0),
           ('excluded','/repo','exec',3,0),('archived','/repo','cli',4,1)",
        &[],
    )
    .unwrap();
    let cli = f.dir.join("codex.js");
    fs::write(&cli, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let cli = spawn_ready_harness(&f, "node", &[cli.to_str().unwrap()], &[]);
    let discovered = f.plugin(CODEX, json!({"op":"discover_sessions"}));
    assert_eq!(
        discovered["sessions"][1]["session_id"], "terminal",
        "{discovered}"
    );
    let resolve = json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"});
    let ambiguous = f.plugin(CODEX, resolve.clone());
    assert_eq!(
        ambiguous,
        json!({
            "ok":false,
            "error_code":"AMBIGUOUS_CALLER",
            "message":"Multiple active Codex threads share this directory; specify --session <session_id> or call from inside the target thread.",
            "candidates":[
                {"session_id":"desktop","title":null,"updated_at":2000},
                {"session_id":"terminal","title":null,"updated_at":1000}
            ]
        })
    );
    let neutral = spawn_named_cat(&f, "terminal");
    let owned = resolve_from_shell(&f, CODEX, &["codex"], "/repo".as_ref());
    assert_eq!(owned, ambiguous);
    let mut send = json!({"op":"resolve_caller","cli_cmd":"send","http_client_pid":f.pid(neutral)});
    for cwd in ["/repo", "/other"] {
        send["cwd"] = json!(cwd);
        let reply = f.plugin(CODEX, send.clone());
        assert_eq!(reply["error_code"], "BINDING_REQUIRED", "{reply}");
        assert!(reply["caller"].is_null());
        let mut selected = send.clone();
        selected["_meta"]["expected_harness"] = json!("codex");
        let reply = f.plugin(CODEX, selected);
        if cwd == "/repo" {
            assert_eq!(reply, ambiguous);
        } else {
            assert_eq!(reply["error_code"], "BINDING_REQUIRED", "{reply}");
        }
    }
    f.env.insert("CODEX_THREAD_ID".into(), "terminal".into());
    assert_eq!(f.plugin(CODEX, send)["caller"]["session_id"], "terminal");
    assert_eq!(f.plugin(CODEX, resolve)["caller"]["session_id"], "terminal");
    f.env.remove("CODEX_THREAD_ID");

    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\n[ \"$1\" = queue ] && [ \"$2\" = --thread ] && [ \"$4\" = --message ] && [ \"$#\" = 5 ] || exit 9\nprintf '%s\\n' \"$3\" >> \"$HOME/queued-threads\"\nprintf '%s' \"$5\" > \"$HOME/card-$3\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let request_a = cito_native::core::state::format_wake_card(
        &json!({"title":"Review"}),
        &[
            json!({"from_user":"alice","from_host_name":"laptop","from_listener_id":"alice-pi",
            "signal_id":"a:request","message":"Review the release.\n\nIs the rollback test present? 👩‍💻"}),
        ],
        "work",
        true,
    );
    let wake = |sid| json!({"op":"wake","session_id":sid,"text":request_a,"checkpoint_only":true});
    for sid in ["excluded", "archived", "missing"] {
        let mut request = wake(sid);
        request["batch_id"] = json!(sid);
        let rejected = f.plugin(CODEX, request);
        assert_eq!(rejected["outcome"], "driver_unavailable", "{rejected}");
        assert_eq!(rejected["queue_written"], false, "{rejected}");
    }
    assert!(!f.home.join("queued-threads").exists());
    let open_calls = f.home.join("mock-calls");
    // A desktop-sourced thread is still queue-only when only the TUI is running.
    let non_desktop = f.plugin(CODEX, wake("desktop"));
    let delivered = json!({"ok":true,"outcome":"delivered","queue_written":true,"queue_confirmed":true,"insertion_unknown":false,"reason":null});
    assert_eq!(non_desktop, delivered);
    assert!(!open_calls.exists());

    let app = spawn_codex_desktop(&f);
    assert!(!f.exited(cli));
    assert_eq!(f.plugin(CODEX, wake("terminal")), delivered);
    assert!(!open_calls.exists());
    let checkpoint = f.plugin(CODEX, wake("desktop"));
    assert_eq!(checkpoint["continue_wake"], true, "{checkpoint}");
    assert_eq!(checkpoint["queue_confirmed"], true, "{checkpoint}");
    assert!(
        !open_calls.exists(),
        "Open must wait for the fenced continuation"
    );
    let mut continuation = wake("desktop");
    continuation["queue_written"] = checkpoint["queue_written"].clone();
    continuation["queue_confirmed"] = checkpoint["queue_confirmed"].clone();
    let receipt = f.plugin(CODEX, continuation);
    assert_eq!(receipt["outcome"], "delivered", "{receipt}");
    assert_eq!(receipt["open_confirmed"], true, "{receipt}");
    for sid in ["terminal", "desktop"] {
        let inserted = fs::read_to_string(f.home.join(format!("card-{sid}"))).unwrap();
        assert_eq!(inserted, request_a);
        assert!(inserted.ends_with("\n```\n↩ work:alice-pi · signal_id: work:a:request"));
    }
    assert_eq!(
        fs::read_to_string(open_calls).unwrap(),
        "-g\ncodex://threads/wake/desktop\n"
    );
    let answer_d = cito_native::core::state::format_wake_card(
        &json!({"title":"Review"}),
        &[
            json!({"from_user":"alice","from_listener_id":"alice-human","signal_id":"d:answer",
            "in_reply_to":"c:decision","message":"Hold the release until rollback is covered."}),
        ],
        "work",
        true,
    );
    let mut answer = wake("desktop");
    answer["text"] = json!(answer_d);
    answer["wake"] = json!(false);
    assert_eq!(f.plugin(CODEX, answer), delivered);
    let inserted = fs::read_to_string(f.home.join("card-desktop")).unwrap();
    assert_eq!(inserted, answer_d);
    assert!(inserted.ends_with(
        "\n```\n↩ work:alice-human · signal_id: work:d:answer · in_reply_to: work:c:decision"
    ));
    assert_eq!(
        fs::read_to_string(f.home.join("mock-calls")).unwrap(),
        "-g\ncodex://threads/wake/desktop\n",
        "Queue-only delivery must not open or start a turn"
    );
    assert_eq!(
        fs::read_to_string(f.home.join("queued-threads")).unwrap(),
        "desktop\nterminal\ndesktop\ndesktop\n"
    );
    f.stop(app);
    f.stop(cli);
}

#[test]
fn codex_tilde_binary_override_is_expanded_and_fail_closed() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let binary = f.home.join("queue");
    script(
        &binary,
        "#!/bin/sh\nprintf 'queue\\n' >> \"$HOME/queue-calls\"\n",
    );
    fs::create_dir_all(f.home.join(".local/bin")).unwrap();
    script(
        &f.home.join(".local/bin/codex"),
        "#!/bin/sh\nprintf 'fallback\\n' >> \"$HOME/queue-calls\"\n",
    );
    let request = json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true});
    f.env.insert("CITO_CODEX_BIN".into(), "~/queue".into());
    let sent = f.plugin(CODEX, request.clone());
    assert_eq!(sent["queue_confirmed"], true, "{sent}");
    fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    for override_path in ["~/queue", "~/missing"] {
        f.env.insert("CITO_CODEX_BIN".into(), override_path.into());
        let failed = f.plugin(CODEX, request.clone());
        assert_eq!(failed["outcome"], "driver_unavailable", "{failed}");
        assert_eq!(failed["queue_written"], false, "{failed}");
    }
    assert_eq!(
        fs::read_to_string(f.home.join("queue-calls")).unwrap(),
        "queue\n"
    );
}

#[test]
fn codex_locked_threads_never_open_desktop() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let app = spawn_codex_desktop(&f);
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute(
        "PRAGMA journal_mode=DELETE; CREATE TABLE threads(id TEXT, cwd TEXT, source TEXT);
         INSERT INTO threads VALUES('cached','/repo','cli'),('direct','/repo','cli')",
        &[],
    )
    .unwrap();
    let resolved = f.plugin(
        CODEX,
        json!({"op":"resolve_caller","meta":{"threadId":"cached"}}),
    );
    assert_eq!(resolved["caller"]["session_id"], "cached", "{resolved}");
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf '%s\\n' \"$3\" >> \"$HOME/queued-threads\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let request = |sid| json!({"op":"wake","session_id":sid,"text":"Wake","checkpoint_only":true});
    db.execute("BEGIN EXCLUSIVE", &[]).unwrap();
    let cached = f.plugin(CODEX, request("cached"));
    assert_eq!(cached["outcome"], "delivered", "{cached}");
    assert!(cached["continue_wake"].is_null(), "{cached}");
    assert_eq!(cached["reason"], "Session database is busy", "{cached}");
    let mut direct = request("direct");
    let locked = f.plugin(CODEX, direct.clone());
    assert_eq!(locked["outcome"], "delivered_unconfirmed", "{locked}");
    assert_eq!(locked["delivered"], false, "{locked}");
    assert_eq!(locked["queue_confirmed"], true, "{locked}");
    assert!(locked["continue_wake"].is_null(), "{locked}");
    direct["queue_written"] = locked["queue_written"].clone();
    direct["queue_confirmed"] = locked["queue_confirmed"].clone();
    assert_eq!(f.plugin(CODEX, direct.clone()), locked);
    db.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(f.plugin(CODEX, direct)["outcome"], "delivered");
    assert!(!f.home.join("mock-calls").exists());
    assert_eq!(
        fs::read_to_string(f.home.join("queued-threads")).unwrap(),
        "cached\ndirect\n"
    );
    f.stop(app);
}

#[test]
fn codex_wake_batch_survives_driver_death_and_releases_rejected_reservation() {
    use sha2::{Digest, Sha256};
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let app = spawn_codex_desktop(&f);
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf 'insert\\n' >> \"$HOME/queue-calls\"\nkill -KILL \"$PPID\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let mut request =
        json!({"op":"wake","session_id":"desktop","batch_id":"interrupted","text":"Wake"});
    let started_at = cito_native::support::now_ms();
    let wake = f.spawn(CODEX, &[], &[]);
    let mut frame = request.clone();
    frame["state_dir"] = json!(f.state);
    frame["env"] = json!(f.env);
    f.send(wake, frame);
    f.eof(wake);
    wait(|| f.exited(wake));
    assert!(f.frames(wake).is_empty());
    let calls = f.home.join("queue-calls");
    assert_eq!(fs::read_to_string(&calls).unwrap(), "insert\n");
    script(
        &queue,
        "#!/bin/sh\nprintf 'insert\\n' >> \"$HOME/queue-calls\"\n",
    );
    let uncertain = f.plugin(CODEX, request.clone());
    assert_eq!(uncertain["outcome"], "delivered_unconfirmed", "{uncertain}");
    assert_eq!(uncertain["queue_written"], true, "{uncertain}");
    assert_eq!(uncertain["queue_confirmed"], false, "{uncertain}");
    assert_eq!(uncertain["insertion_unknown"], true, "{uncertain}");
    assert!(!f.home.join("mock-calls").exists());
    assert_eq!(fs::read_to_string(&calls).unwrap(), "insert\n");

    let path = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"desktop")));
    let mut ledger = read_json(&path);
    let reserved_at = ledger["wake_batches"][0][2].as_u64().unwrap();
    assert!((started_at..=cito_native::support::now_ms()).contains(&reserved_at));
    let mut batches = vec![json!(["interrupted", "in_flight", reserved_at])];
    assert_eq!(ledger["wake_batches"], json!(batches));
    batches.extend((1..128).map(|i| json!([format!("batch-{i}"), "confirmed"])));
    ledger["wake_batches"] = json!(batches);
    fs::write(&path, ledger.to_string()).unwrap();

    let interrupted = request.clone();
    request["batch_id"] = json!("recoverable");
    request["checkpoint_only"] = json!(true);
    f.env.insert(
        "CITO_CODEX_BIN".into(),
        f.dir.join("missing").display().to_string(),
    );
    let missing = f.plugin(CODEX, request.clone());
    assert_eq!(missing["reason"], "Codex binary was not found", "{missing}");
    assert_eq!(missing["queue_written"], false, "{missing}");
    assert_eq!(read_json(&path), ledger);
    // An executable with a missing interpreter cannot spawn or submit anything.
    let rejected = f.dir.join("rejected");
    script(
        &rejected,
        &format!("#!{}\n", f.dir.join("no-interpreter").display()),
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), rejected.display().to_string());
    let failed = f.plugin(CODEX, request.clone());
    assert_eq!(failed["outcome"], "driver_unavailable", "{failed}");
    assert_eq!(failed["queue_written"], false, "{failed}");
    let rolled_back = read_json(&path);
    assert_eq!(rolled_back["wake_batches"].as_array().unwrap().len(), 128);
    assert_eq!(rolled_back, ledger);
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    assert_eq!(f.plugin(CODEX, interrupted), uncertain);
    assert_eq!(fs::read_to_string(&calls).unwrap(), "insert\n");
    let confirmed = f.plugin(CODEX, request.clone());
    assert_eq!(confirmed["queue_confirmed"], true, "{confirmed}");
    assert_eq!(confirmed["continue_wake"], true, "{confirmed}");
    batches.remove(1);
    batches.push(json!(["recoverable", "confirmed"]));
    let checkpoint = read_json(&path);
    assert_eq!(checkpoint["wake_batches"], json!(batches));
    assert_eq!(
        checkpoint["open_batches"],
        json!([["recoverable", "pending"]])
    );
    // Lose the host receipt again; the confirmed reservation must lead to the
    // same fenced routing checkpoint without needing the queue executable.
    fs::remove_file(&queue).unwrap();
    assert_eq!(f.plugin(CODEX, request.clone()), confirmed);
    assert!(!f.home.join("mock-calls").exists());
    request["queue_written"] = confirmed["queue_written"].clone();
    request["queue_confirmed"] = confirmed["queue_confirmed"].clone();
    let open = std::path::Path::new(&f.env["CITO_OPEN_BIN"]);
    let original_open = fs::read_to_string(open).unwrap();
    script(open, "#!/bin/sh\nexit 1\n");
    let failed_open = f.plugin(CODEX, request.clone());
    assert_eq!(failed_open["delivered"], false, "{failed_open}");
    assert_eq!(failed_open["queue_confirmed"], true, "{failed_open}");
    assert_eq!(failed_open["open_confirmed"], false, "{failed_open}");
    script(open, &original_open);
    f.stop(app);
    let offline = f.plugin(CODEX, request.clone());
    assert_eq!(offline["delivered"], false, "{offline}");
    assert_eq!(
        offline["reason"], "Codex desktop is not running",
        "{offline}"
    );
    assert!(!f.home.join("mock-calls").exists());
    let app = spawn_codex_desktop(&f);
    let completed = f.plugin(CODEX, request.clone());
    assert_eq!(completed["open_confirmed"], true, "{completed}");
    let opens = fs::read(f.home.join("mock-calls")).unwrap();
    request["queue_written"] = json!(false); // Lost the host's open receipt too.
    assert_eq!(f.plugin(CODEX, request), completed);
    assert_eq!(fs::read(f.home.join("mock-calls")).unwrap(), opens);
    assert_eq!(fs::read_to_string(&calls).unwrap(), "insert\ninsert\n");
    fs::remove_file(f.home.join("mock-calls")).unwrap();
    // A nonzero exit can come after insertion (for example, during resume).
    script(
        &queue,
        "#!/bin/sh\nprintf 'insert\\n' >> \"$HOME/queue-calls\"\nexit 1\n",
    );
    let failed_receipt =
        json!({"op":"wake","session_id":"desktop","batch_id":"failed-receipt","text":"Wake"});
    let uncertain = f.plugin(CODEX, failed_receipt.clone());
    assert_eq!(uncertain["insertion_unknown"], true, "{uncertain}");
    assert_eq!(f.plugin(CODEX, failed_receipt), uncertain);
    assert_eq!(
        fs::read_to_string(calls).unwrap(),
        "insert\ninsert\ninsert\n"
    );
    assert!(!f.home.join("mock-calls").exists());
    f.stop(app);
}

#[test]
fn codex_full_unconfirmed_wake_ledger_rejects_new_batches_without_submission() {
    use sha2::{Digest, Sha256};
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let path = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"thread")));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let batches: Vec<_> = (0..128)
        .map(|i| json!([format!("batch-{i}"), "in_flight"]))
        .collect();
    let ledger = json!({"wake_batches":batches});
    fs::write(&path, ledger.to_string()).unwrap();
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf 'insert\\n' >> \"$HOME/queue-calls\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());

    let mut request = json!({"op":"wake","session_id":"thread","batch_id":"new","text":"Wake"});
    let rejected = f.plugin(CODEX, request.clone());
    assert_eq!(rejected["outcome"], "driver_unavailable", "{rejected}");
    assert_eq!(rejected["queue_written"], false, "{rejected}");
    assert_eq!(
        rejected["reason"], "Codex wake batch ledger is full of unconfirmed sends",
        "{rejected}"
    );
    assert_eq!(read_json(&path), ledger);
    request["batch_id"] = json!("batch-0");
    let replay = f.plugin(CODEX, request.clone());
    assert_eq!(replay["queue_written"], true, "{replay}");
    assert_eq!(replay["queue_confirmed"], false, "{replay}");
    assert_eq!(replay["insertion_unknown"], true, "{replay}");
    assert_eq!(read_json(&path), ledger);

    let mut invalid = ledger;
    invalid["wake_batches"][0][1] = json!("unknown");
    fs::write(&path, invalid.to_string()).unwrap();
    let rejected = f.plugin(CODEX, request);
    assert_eq!(
        rejected["reason"], "Invalid wake batch ledger",
        "{rejected}"
    );
    assert_eq!(rejected["queue_written"], false, "{rejected}");
    assert_eq!(read_json(&path), invalid);
    assert!(!f.home.join("queue-calls").exists());
}

#[test]
fn codex_queue_literal_arguments_and_open_retry_do_not_duplicate_insertion() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let _app = spawn_codex_desktop(&f);
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/queue-args\"\nprintf '%s' \"$CODEX_HOME\" > \"$HOME/queue-home\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    f.env.insert(
        "CODEX_HOME".into(),
        f.dir.join("wrong").display().to_string(),
    );
    let request = json!({"op":"wake","session_id":"thread/a?# b","text":"a message with spaces"});
    assert_eq!(f.plugin(CODEX, request.clone())["outcome"], "delivered");
    assert_eq!(
        fs::read_to_string(f.home.join("queue-home")).unwrap(),
        f.home.join(".codex").to_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(f.home.join("queue-args")).unwrap(),
        "queue\n--thread\nthread/a?# b\n--message\na message with spaces\n"
    );
    assert!(fs::read_to_string(f.home.join("mock-calls"))
        .unwrap()
        .contains("codex://threads/wake/thread%2Fa%3F%23%20b"));
    // The queue command is authoritative for insertion. An unreadable activity
    // database can degrade the post-queue attribution, but must not veto the command.
    fs::create_dir_all(f.home.join(".codex")).unwrap();
    fs::write(f.home.join(".codex/state_5.sqlite"), b"invalid database").unwrap();
    let mut checkpoint = request.clone();
    checkpoint["checkpoint_only"] = json!(true);
    let receipt = f.plugin(CODEX, checkpoint);
    assert_eq!(receipt["queue_confirmed"], true, "{receipt}");
    assert_eq!(receipt["continue_wake"], true, "{receipt}");
    assert!(receipt["reason"].is_string(), "{receipt}");
    assert_eq!(
        fs::read_to_string(f.home.join("queue-args"))
            .unwrap()
            .lines()
            .count(),
        10
    );
    let mut retry = request;
    retry["queue_written"] = json!(true);
    let result = f.plugin(CODEX, retry.clone());
    assert_eq!(result["outcome"], "delivered_unconfirmed");
    assert!(result["open_confirmed"].is_null(), "{result}");
    retry["queue_confirmed"] = json!(true);
    assert_eq!(f.plugin(CODEX, retry.clone())["outcome"], "delivered");
    script(
        std::path::Path::new(&f.env["CITO_OPEN_BIN"]),
        "#!/bin/sh\nexit 1\n",
    );
    assert_eq!(f.plugin(CODEX, retry)["open_confirmed"], false);
    assert_eq!(
        fs::read_to_string(f.home.join("queue-args"))
            .unwrap()
            .lines()
            .count(),
        10
    );
}
#[test]
fn codex_batch_recovers_insertion_but_requires_authoritative_open_routing() {
    use cito_native::support::MAX_WAKE_RECEIPTS;
    use sha2::{Digest, Sha256};
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let _app = spawn_codex_desktop(&f);
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf 'insert\\n' >> \"$HOME/queue-calls\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let mut request = json!({"op":"wake","session_id":"desktop","batch_id":"batch","text":"Wake","checkpoint_only":true});
    let initial = f.plugin(CODEX, request.clone());
    assert_eq!(initial["continue_wake"], true, "{initial}");
    assert_eq!(initial["queue_confirmed"], true, "{initial}");
    request["queue_written"] = json!(true);
    request["queue_confirmed"] = json!(false);
    let retry = || f.plugin(CODEX, request.clone());
    let path = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"desktop")));
    let checkpoint = fs::read(&path).unwrap();
    for broken in [None, Some(b"not json".as_slice())] {
        if let Some(bytes) = broken {
            fs::write(&path, bytes).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        let result = retry();
        assert_eq!(result["queue_written"], true, "{result}");
        assert_eq!(result["queue_confirmed"], false, "{result}");
    }
    fs::write(&path, &checkpoint).unwrap();
    let db_path = f.home.join(".codex/state_5.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    fs::write(&db_path, b"not a database").unwrap();
    let deferred = retry();
    assert_eq!(deferred["queue_confirmed"], true, "{deferred}");
    assert_eq!(deferred["delivered"], false, "{deferred}");
    assert!(deferred["reason"].is_string(), "{deferred}");
    assert!(!f.home.join("mock-calls").exists());
    fs::remove_file(&db_path).unwrap();
    let db = cito_native::database::Database::open(&db_path).unwrap();
    db.execute("CREATE TABLE threads(id TEXT, source TEXT); INSERT INTO threads VALUES ('desktop','vscode')", &[]).unwrap();
    let oversized: Vec<_> = (0..=MAX_WAKE_RECEIPTS)
        .map(|n| json!([format!("batch-{n}"), "pending"]))
        .collect();
    for malformed in [
        json!([["batch", "confirmed"], ["batch", "pending"]]),
        json!(oversized),
    ] {
        let mut ledger: Value = serde_json::from_slice(&checkpoint).unwrap();
        ledger["open_batches"] = malformed;
        fs::write(&path, ledger.to_string()).unwrap();
        let rejected = retry();
        assert_eq!(rejected["delivered"], false, "{rejected}");
        assert_eq!(
            rejected["reason"], "Invalid Codex open batch ledger",
            "{rejected}"
        );
        let persisted = read_json(&path);
        assert_eq!(persisted["open_batches"], ledger["open_batches"]);
        assert_eq!(persisted["wake_batches"], ledger["wake_batches"]);
        assert!(!f.home.join("mock-calls").exists());
    }
    fs::write(&path, checkpoint).unwrap();
    let opened = retry();
    assert_eq!(opened["open_confirmed"], true, "{opened}");
    assert!(fs::read_to_string(f.home.join("mock-calls"))
        .unwrap()
        .contains("codex://threads/wake/desktop"));
    assert_eq!(
        fs::read_to_string(f.home.join("queue-calls")).unwrap(),
        "insert\n"
    );
}

#[test]
fn codex_confirmed_insertion_survives_handoff_without_a_local_plugin_receipt() -> Result<(), String>
{
    use cito_native::core::{
        config::HubTrust,
        state::{endpoint_takeover_allowed, handoff_confirmed_dispatch, LocalState},
    };
    use cito_native::support::{activity_ledger_path, now_ms, process_start};
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let old = spawn_codex_desktop(&f);
    let new = spawn_codex_desktop(&f);
    let identity = |child| json!({"started_at":process_start(f.pid(child)).unwrap()}).to_string();
    let (old_pid, old_identity, new_pid, new_identity) =
        (f.pid(old), identity(old), f.pid(new), identity(new));
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf 'insert\\n' >> \"$HOME/queue-calls\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let local = LocalState::open(&f.state)?;
    local.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,binding_generation,owner_token,hub_url,endpoint_pid,process_identity) VALUES('local','target','none#alice','alice','host','host','codex','thread','','Target','','workspace','ACTIVE',1,'old','local://',?,?)", &[json!(old_pid),json!(old_identity)])?;
    local.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','signal','target',1,1,'alice','host','','wake','2026-01-01T00:00:00.000Z',?,'RECEIVED','local://','none#alice')", &[json!(now_ms()+60_000)])?;
    let previous = local.listener("local", "target")?.unwrap();
    let claimed = local.claim_wake_batch_for("local", &previous, false, HubTrust::Untrusted)?;
    let batch = &claimed[0];
    let wake = |batch: &Value| json!({"op":"wake","session_id":"thread","batch_id":batch["batch_id"],"text":batch["batch_card"],"checkpoint_only":true});
    let receipt = f.plugin(CODEX, wake(batch));
    assert_eq!(receipt["continue_wake"], true, "{receipt}");
    assert_eq!(receipt["queue_confirmed"], true, "{receipt}");
    assert!(local.finish_wake_batch(
        &previous,
        batch,
        "DISPATCHING",
        None,
        receipt["queue_written"] == true,
        receipt["queue_confirmed"] == true,
        false,
        false
    )?);
    let candidate = json!({"endpoint_pid":new_pid,"process_identity":new_identity});
    assert!(!endpoint_takeover_allowed(&previous, &candidate));
    f.stop(old);
    assert!(endpoint_takeover_allowed(&previous, &candidate));
    let count = local.db.transaction(|c| {
        c.execute("UPDATE local_listeners SET binding_generation=2,owner_token='new',endpoint_pid=?,process_identity=?,dispatcher_token=NULL,lease_until_ms=0", &[json!(new_pid), json!(new_identity)])?;
        let next = &c.query("SELECT * FROM local_listeners", &[])?[0];
        handoff_confirmed_dispatch(c, &previous, next)
    })?;
    assert_eq!(count, 1);
    let next = local.listener("local", "target")?.unwrap();
    let retry = local.claim_wake_batch_for("local", &next, false, HubTrust::Untrusted)?;
    assert_eq!(retry.len(), 1);
    let retry = &retry[0];
    for key in ["batch_id", "batch_card", "batch_expires_at_ms"] {
        assert_eq!(retry[key], batch[key]);
    }
    assert_eq!(retry["queue_confirmed"], 1);
    assert_eq!(retry["queue_written"], 1);
    let path = activity_ledger_path(&json!({"state_dir":f.state,"env":f.env}), "codex", "thread");
    fs::remove_file(path).unwrap();
    let mut resume = wake(retry);
    // Confirmation alone still proves insertion if the redundant bit is absent.
    resume["queue_confirmed"] = json!(retry["queue_confirmed"] == 1);
    let resumed = f.plugin(CODEX, resume);
    assert_eq!(resumed["open_confirmed"], true, "{resumed}");
    assert_eq!(resumed["queue_confirmed"], true, "{resumed}");
    assert_eq!(
        fs::read_to_string(f.home.join("queue-calls")).unwrap(),
        "insert\n"
    );
    f.stop(new);
    Ok(())
}

#[test]
fn codex_large_queue_uses_stdio_with_resolved_home_and_does_not_replay() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let queue = f.dir.join("queue");
    let selected = f.dir.join("selected");
    script(
        &queue,
        r#"#!/usr/bin/env python3
import base64, hashlib, json, os, pathlib, sys
root = pathlib.Path(os.environ['TMPDIR'])
assert os.environ['CODEX_HOME'] == os.environ['CITO_CODEX_HOME']
assert sys.argv[1:] == ['app-server', 'proxy']
reader, writer = sys.stdin.buffer, sys.stdout.buffer
assert reader.readline() == b'GET /rpc HTTP/1.1\r\n'
headers = {}
while (line := reader.readline()) != b'\r\n':
    name, value = line.split(b':', 1)
    headers[name.lower()] = value.strip()
key = headers[b'sec-websocket-key']
assert len(base64.b64decode(key)) == 16
accept = base64.b64encode(hashlib.sha1(key + b'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest())
writer.write(b'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ' + accept + b'\r\n\r\n')
writer.flush()
def receive(opcode=1):
    flags, marker = reader.read(2)
    assert flags == 128 | opcode and marker & 128
    length = marker & 127
    if length in (126, 127):
        length = int.from_bytes(reader.read({126: 2, 127: 8}[length]), 'big')
    mask = reader.read(4)
    return bytes(byte ^ mask[i % 4] for i, byte in enumerate(reader.read(length)))
def request():
    return json.loads(receive())
def send(flags, payload):
    assert len(payload) < 126
    writer.write(bytes([flags, len(payload)]) + payload)
    writer.flush()
def reply(request, result):
    send(0x81, json.dumps({'id': request['id'], 'result': result}).encode())
init = request()
assert init['method'] == 'initialize' and init['params']['capabilities']['experimentalApi']
reply(init, {})
assert request()['method'] == 'initialized'
queue = request()
assert queue['method'] == 'thread/queue/add'
assert queue['params']['threadId'] == 'session-a'
with (root / 'queue-calls').open('a') as calls:
    calls.write('insert\n')
(root / 'card').write_text(queue['params']['input'][0]['text'])
if os.environ.get('DROP_QUEUE_RESPONSE') == '1':
    sys.exit(0)
answer = json.dumps({'id': queue['id'], 'result': {'queuedSubmission': {'id': 'queued'}}}).encode()
send(0x01, answer[:17])
send(0x89, b'ping')
assert receive(10) == b'ping'
send(0x80, answer[17:])
if reader.read(1):
    (root / 'unexpected-after-queue').touch()
"#,
    );
    for (key, value) in [
        ("CITO_CODEX_BIN", queue),
        ("CITO_CODEX_HOME", selected),
        ("CODEX_HOME", f.dir.join("wrong")),
    ] {
        f.env.insert(key.into(), value.display().to_string());
    }
    let text = "literal ' \"\n$value α".repeat(24_000);
    let request = json!({"op":"wake","session_id":"session-a","text":text,"checkpoint_only":true});
    let receipt = f.plugin(CODEX, request.clone());
    assert_eq!(receipt["outcome"], "delivered", "{receipt}");
    assert_eq!(receipt["queue_confirmed"], true, "{receipt}");
    assert_eq!(fs::read_to_string(f.dir.join("card")).unwrap(), text);
    assert!(!f.dir.join("unexpected-after-queue").exists());
    f.env.insert("DROP_QUEUE_RESPONSE".into(), "1".into());
    let mut request = request;
    request["batch_id"] = json!("lost-proxy-receipt");
    let uncertain = f.plugin(CODEX, request.clone());
    assert_eq!(uncertain["outcome"], "delivered_unconfirmed", "{uncertain}");
    assert_eq!(uncertain["queue_written"], true, "{uncertain}");
    assert_eq!(uncertain["queue_confirmed"], false, "{uncertain}");
    assert_eq!(uncertain["insertion_unknown"], true, "{uncertain}");
    assert!(uncertain["continue_wake"].is_null(), "{uncertain}");
    assert_eq!(f.plugin(CODEX, request), uncertain);
    assert!(!f.home.join("mock-calls").exists());
    assert_eq!(
        fs::read_to_string(f.dir.join("queue-calls")).unwrap(),
        "insert\ninsert\n"
    );
}
