use super::*;
use cito_native::core::state::LocalState;
use std::os::unix::net::UnixListener;

pub(super) struct Sandbox(pub(super) PathBuf);
impl Sandbox {
    pub(super) fn new() -> Self {
        let path = Path::new("/tmp").join(format!("cito-claude-{}", random_hex(8)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    pub(super) fn req(&self) -> Value {
        json!({"state_dir":self.0,"env":{"HOME":self.0,"CITO_CLAUDE_HOME":self.0,"CITO_CONFIG_PATH":""}})
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn generated_commands_bind_profile_and_preserve_unowned_hooks() {
    let root = Sandbox::new();
    let profile = root.0.join("personal's profile");
    let config = root.0.join("custom profile.json");
    let hook = profile.join("runtime/plugins/claude/bin/cito-claude-hook");
    let mut req = root.req();
    req["state_dir"] = json!(profile);
    req["env"]["CITO_CONFIG_PATH"] = json!(config);
    req["op"] = json!("setup_apply");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        "#!/bin/sh\nprintf '%s\n%s' \"$CITO_STATE_DIR\" \"$CITO_CONFIG_PATH\"\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    let foreign = json!({"hooks":[{"type":"command","command":"/opt/sample/cito-claude-hook"}, {"type":"command","command":format!("{} --custom", shell_quote(hook.to_str().unwrap()))},{"type":"prompt","command":hook}]});
    let settings = root.0.join("settings.json");
    fs::write(&settings, json!({"hooks":{"Stop":[foreign,{"hooks":[{"type":"command","command":shell_quote(hook.to_str().unwrap())}]}],"Custom":[]},"theme":"dark"}).to_string()).unwrap();
    setup(&req).unwrap();
    let doc = read_json(&settings).unwrap();
    assert_eq!(doc["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert_eq!(doc["hooks"]["Stop"][0], foreign);
    let command = doc["hooks"]["Stop"][1]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    let output = std::process::Command::new("/bin/sh")
        .env_clear()
        .args(["-c", command])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}\n{}", profile.display(), config.display())
    );
    let registration = read_json(&root.0.join(".claude.json")).unwrap();
    let server = &registration["mcpServers"]["cito"];
    assert_eq!(server["command"], json!(profile.join("bin/cito-mcp")));
    assert_eq!(
        server["env"],
        json!({"CITO_CLAUDE_CHANNEL":"1","CITO_STATE_DIR":profile,"CITO_CONFIG_PATH":config})
    );
    assert!(EVENTS.iter().all(|event| doc["hooks"][event].is_array()));
    let repeated = setup(&req).unwrap();
    assert!(repeated["actions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|action| action["status"] == "unchanged"));
    req["op"] = json!("setup_inspect");
    assert_eq!(setup(&req).unwrap()["configured"], true);
    // Changing the selector must replace the previous generated hook, not
    // append a second hook or match unrelated commands with the same basename.
    req["op"] = json!("setup_apply");
    req["env"]["CITO_CONFIG_PATH"] = json!(root.0.join("work.json"));
    setup(&req).unwrap();
    let updated = read_json(&settings).unwrap();
    assert_eq!(updated["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert!(updated["hooks"]["Stop"][1]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("work.json"));
    req["op"] = json!("setup_remove");
    setup(&req).unwrap();
    assert_eq!(
        read_json(&settings).unwrap(),
        json!({"hooks":{"Stop":[foreign],"Custom":[]},"theme":"dark"})
    );
    assert_eq!(read_json(&root.0.join(".claude.json")).unwrap(), json!({}));
}

#[test]
fn setup_preflights_both_configs_on_apply_and_remove() {
    let root = Sandbox::new();
    let mut req = root.req();
    let settings = root.0.join("settings.json");
    let registration = root.0.join(".claude.json");
    fs::write(&settings, r#"{"hooks":{"Stop":false}}"#).unwrap();
    req["op"] = json!("setup_apply");
    assert!(setup(&req).is_err());
    assert!(!registration.exists());
    fs::remove_file(&settings).unwrap();
    setup(&req).unwrap();
    let before = fs::read(&registration).unwrap();
    fs::write(&settings, b"{").unwrap();
    req["op"] = json!("setup_remove");
    assert!(setup(&req).is_err());
    assert_eq!(fs::read(&registration).unwrap(), before);
    assert_eq!(fs::read(&settings).unwrap(), b"{");
}

#[test]
fn stale_sidecar_cannot_restore_a_previous_hook_credential() {
    let root = Sandbox::new();
    let mut hook = root.req();
    let p = std::process::id();
    hook["env"]["CLAUDE_CODE_MESSAGING_SOCKET"] = json!("/tmp/first.sock");
    hook["env"]["CLAUDE_CODE_MESSAGING_TOKEN"] = json!("previous");
    record_binding(&hook, p, "session-a", "/repo").unwrap();
    let mut channel = hook.clone();
    channel["_binding_source"] = json!("channel");
    for (socket, credential) in [
        ("/tmp/first.sock", "rotated"),
        ("/tmp/second.sock", "new-socket"),
    ] {
        hook["env"]["CLAUDE_CODE_MESSAGING_SOCKET"] = json!(socket);
        hook["env"]["CLAUDE_CODE_MESSAGING_TOKEN"] = json!(credential);
        record_binding(&hook, p, "session-a", "/repo").unwrap();
        record_binding(&channel, p, "claude-fallback", "/different").unwrap();
        let endpoint = read_json(&binding_path(&hook, p)).unwrap();
        assert_eq!(endpoint["messaging_socket"], socket);
        assert_eq!(endpoint["messaging_token"], credential);
        assert_eq!(endpoint["session_id"], "session-a");
    }
}

fn local(root: &Sandbox) -> LocalState {
    let db = LocalState::open(&root.0).unwrap();
    db.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url,binding_generation) VALUES('work','c_hook','none#alice','alice','host','laptop','claude','session-a','/repo','Work','','workspace','ACTIVE','https://hub.example.com',1)", &[]).unwrap();
    db
}
fn insert_batch(local: &LocalState, batch: &str, seq: u32, state: &str) {
    local.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,batch_id,queue_written,queue_confirmed,hub_url,principal_id) VALUES('work',?1,'c_hook',?2,1,'bob','desktop','','Wake','now',9999999999999,?3,?1,1,1,'https://hub.example.com','none#alice')", &[json!(batch),json!(seq),json!(state)]).unwrap();
}

#[test]
fn expired_unsent_batch_is_never_eligible_for_hook_or_immediate_output() {
    let root = Sandbox::new();
    let local = local(&root);
    let req = root.req();
    let sid = "session-a";
    for batch in ["expired", "live"] {
        let wake = json!({"batch_id":batch,"text":batch,"signals":[{"hub":"work"}]});
        assert!(matches!(
            append_wake(&req, sid, &wake, None).unwrap(),
            WakeRoute::Queued { appended: true }
        ));
        insert_batch(
            &local,
            batch,
            if batch == "live" { 2 } else { 1 },
            if batch == "live" {
                "DISPATCHED"
            } else {
                "EXPIRED_UNSENT"
            },
        );
        assert_eq!(immediate_wake_allowed(&req, sid, &wake), batch == "live");
    }
    let (current, stale) = eligible_hook_wakes(&req, &[sid], "Stop").unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["content"], "live");
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0]["batch_id"], "expired");
}

#[test]
fn revoked_batch_does_not_block_later_sqlite_ack() {
    let root = Sandbox::new();
    let local = local(&root);
    let req = root.req();
    for (i, batch) in ["revoked", "live"].into_iter().enumerate() {
        insert_batch(&local, batch, i as u32 + 1, "DISPATCHED");
        append_wake(
            &req,
            "session-a",
            &json!({"batch_id":batch,"text":batch,"signals":[{"hub":"work"}]}),
            None,
        )
        .unwrap();
    }
    let (wakes, _) = eligible_hook_wakes(&req, &["session-a"], "Stop").unwrap();
    let sessions = ["session-a".to_owned()];
    settle_wakes(&req, &sessions, &wakes, false).unwrap();
    local
        .db
        .execute(
            "UPDATE local_signals SET batch_id=NULL WHERE signal_id='revoked'",
            &[],
        )
        .unwrap();
    let settled = local_hook_acks(&req, wakes);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["batch_id"], "live");
    assert_eq!(
        local
            .db
            .query("SELECT signal_id FROM pending_hub_acks", &[])
            .unwrap(),
        vec![json!({"signal_id":"live"})]
    );
    settle_wakes(&req, &sessions, &settled, true).unwrap();
    assert_eq!(
        drain_wakes(&req, &["session-a"]).unwrap()[0]["batch_id"],
        "revoked"
    );
}

#[test]
fn standalone_bound_keeps_unrendered_and_tracked_rows() {
    let root = Sandbox::new();
    let req = root.req();
    let append = |batch| {
        append_wake(
            &req,
            "session-a",
            &json!({"batch_id":batch,"text":"context","wake":false}),
            None,
        )
    };
    for i in 0..STANDALONE_LIMIT {
        append(format!("standalone-{i}")).unwrap();
    }
    assert!(append("overflow".into()).is_err());
    assert!(append_wake(
        &req,
        "session-a",
        &json!({"batch_id":"tracked","text":"tracked","signals":[{"hub":"work"}]}),
        None
    )
    .is_ok());
    let rows = drain_wakes(&req, &["session-a"]).unwrap();
    settle_wakes(&req, &["session-a".into()], &rows[..1], false).unwrap();
    append("fresh".into()).unwrap();
    let rows = drain_wakes(&req, &["session-a"]).unwrap();
    assert_eq!(rows.len(), STANDALONE_LIMIT + 1);
    assert!(!rows.iter().any(|row| row["batch_id"] == "standalone-0"));
    assert!(rows.iter().any(|row| row["batch_id"] == "tracked"));
    assert!(rows.iter().any(|row| row["batch_id"] == "fresh"));
}

#[test]
fn concurrent_sidecar_starts_recover_only_the_abandoned_socket() {
    let root = Sandbox::new();
    let path = root.0.join("bridge.sock");
    drop(UnixListener::bind(&path).unwrap());
    let gate = std::sync::Barrier::new(4);
    let listeners = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    gate.wait();
                    bind_bridge(&path)
                })
            })
            .collect();
        starts
            .into_iter()
            .filter_map(|start| start.join().unwrap().ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(listeners.len(), 1);
    let inode = fs::metadata(&path).unwrap().ino();
    // No reader responds to probes, but a completed connect proves ownership.
    assert!(bind_bridge(&path).is_err());
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    let mut client = UnixStream::connect(&path).unwrap();
    client.write_all(b"winner").unwrap();
    drop(client);
    listeners[0].set_nonblocking(true).unwrap();
    let mut bytes = Vec::new();
    while let Ok((mut peer, _)) = listeners[0].accept() {
        peer.read_to_end(&mut bytes).unwrap();
    }
    assert_eq!(bytes, b"winner");
}

#[test]
fn passive_wake_never_contacts_uds_and_waits_for_prompt() {
    let root = Sandbox::new();
    let req = root.req();
    let path = root.0.join("provider.sock");
    let server = UnixListener::bind(&path).unwrap();
    server.set_nonblocking(true).unwrap();
    let wake = json!({"batch_id":"passive","text":"next prompt only","wake":false});
    assert!(!immediate_wake_allowed(&req, "session-a", &wake));
    assert!(matches!(
        deliver_uds(
            &req,
            "session-a",
            "session-a",
            &wake,
            path.to_str().unwrap(),
            None,
            None
        )
        .unwrap(),
        WakeRoute::Unavailable
    ));
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    append_wake(&req, "session-a", &wake, None).unwrap();
    assert!(eligible_hook_wakes(&req, &["session-a"], "Stop")
        .unwrap()
        .0
        .is_empty());
    assert_eq!(
        eligible_hook_wakes(&req, &["session-a"], "UserPromptSubmit")
            .unwrap()
            .0[0]["content"],
        "next prompt only"
    );
}

#[test]
fn old_custom_title_survives_large_transcript_and_valid_rename_wins() {
    let root = Sandbox::new();
    let req = root.req();
    let dir = transcript_dir(&req, "/repo");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session-a.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"custom-title","customTitle":"Planning"})
    )
    .unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"assistant","message":"x".repeat(160*1024)})
    )
    .unwrap();
    assert_eq!(
        title(&req, "session-a", "/repo").as_deref(),
        Some("Planning")
    );
    writeln!(
        file,
        "{}",
        json!({"type":"custom-title","customTitle":"Review"})
    )
    .unwrap();
    write!(file, "{{\"type\":\"custom-title\",\"customTitle\":\"torn").unwrap();
    assert_eq!(title(&req, "session-a", "/repo").as_deref(), Some("Review"));
}

#[test]
fn unread_badge_clear_requires_an_anchored_ascii_count() {
    let root = Sandbox::new();
    let req = root.req();
    let sid = "session-a";
    let path = root.0.join("claude/badges").join(sid);
    for (input, expected) in [
        ("◉ Cito · 123", "◉ Cito"),
        ("◉ Cito · 99+", "◉ Cito"),
        ("Cito · 42", "Cito · 42"),
        ("Cito · 42 (3)", "Cito · 42"),
        ("Working · 42", "Working · 42"),
        ("Cito · ", "Cito · "),
        ("Cito · 2 ", "Cito · 2 "),
        ("Cito · ٢", "Cito · ٢"),
        ("Cito · 2+", "Cito · 2+"),
        ("Working ()", "Working ()"),
        ("Working (٢)", "Working (٢)"),
        ("Working (2) later", "Working (2) later"),
        ("Working (2) (3)", "Working (2)"),
    ] {
        badge(&req, sid, Some(input)).unwrap();
        clear_unread_badge(&req, sid);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{expected}\n"));
    }
}

#[test]
fn session_exit_clears_canonical_and_owned_alias_badges_only() {
    let root = Sandbox::new();
    let req = root.req();
    let static_manifest: Value = serde_json::from_str(include_str!("hooks/hooks.json")).unwrap();
    assert!(EVENTS.contains(&"SessionEnd"));
    assert!(static_manifest["hooks"]["SessionEnd"].is_array());
    for sid in ["session-a", "claude-42", "session-b"] {
        badge(&req, sid, Some("Working (2)")).unwrap();
    }
    atomic_write(&root.0.join("claude/aliases/session-a"), b"claude-42\n").unwrap();
    clear_session_badges(&req, "session-a", 42).unwrap();
    assert!(!root.0.join("claude/badges/session-a").exists());
    assert!(!root.0.join("claude/badges/claude-42").exists());
    assert!(root.0.join("claude/badges/session-b").exists());
}

#[test]
fn uds_reply_uses_remaining_deadline_and_uncertain_send_is_not_replayed() {
    let root = Sandbox::new();
    let req = root.req();
    let socket = root.0.join("provider.sock");
    let server = UnixListener::bind(&socket).unwrap();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (read, observed) = std::sync::mpsc::channel();
    let peer = std::thread::spawn(move || {
        assert!(poll_until(
            &mut [libc::pollfd {
                fd: server.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0
            }],
            Some(Instant::now() + Duration::from_secs(2))
        )
        .unwrap());
        let mut stream = server.accept().unwrap().0;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut wire = String::new();
        stream.read_to_string(&mut wire).unwrap();
        read.send(wire).unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(3));
    });
    let wake = json!({"batch_id":"deadline","text":"content"});
    let start = Instant::now();
    let result = deliver_uds(
        &req,
        "session-a",
        "wire-id",
        &wake,
        socket.to_str().unwrap(),
        Some("sample-token"),
        Some(now_ms() + 250),
    );
    let elapsed = start.elapsed();
    drop(release);
    peer.join().unwrap();
    assert!(
        elapsed < Duration::from_secs(1),
        "Delivery exceeded the remaining budget: {elapsed:?}"
    );
    assert!(matches!(result.unwrap(), WakeRoute::Unknown));
    let wire = observed.recv().unwrap();
    let frames: Vec<Value> = wire
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames[0], json!({"type":"auth","token":"sample-token"}));
    assert_eq!(frames[1]["session_id"], "wire-id");
    assert!(matches!(
        deliver_uds(
            &req,
            "session-a",
            "wire-id",
            &wake,
            socket.to_str().unwrap(),
            None,
            None
        )
        .unwrap(),
        WakeRoute::Unknown
    ));
}
