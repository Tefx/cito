use super::*;
use std::{
    io::Write,
    os::fd::AsRawFd,
    process::{Child, Stdio},
};

fn start(f: &Fixture) -> usize {
    f.spawn(built_ui(), &["--daemon-stdio"], &[])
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
        f.send(ui, json!({"op":"reopen_ui","reopen_id":id}));
        wait_for(REOPEN_TIMEOUT, || {
            assert!(!f.exited(ui), "{}", f.output(ui, true));
            f.frames_for(ui, "reopen_ack").any(|f| f["reopen_id"] == id)
        });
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
    f.send(ui, json!({"op":"reopen_ui","reopen_id":"barrier"}));
    wait_for(REOPEN_TIMEOUT, || {
        f.frames_for(ui, "reopen_ack")
            .any(|f| f["reopen_id"] == "barrier")
    });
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
    let output = child.0.stdout.take().unwrap();
    // A reopen ack echoes the inbound ID verbatim. An adversarial ID below
    // the request cap produces a write larger than a Darwin pipe can buffer.
    let action = json!({"op":"reopen_ui","reopen_id":"x".repeat(REQUEST_LIMIT / 2)});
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
    wait_for(REOPEN_TIMEOUT, || {
        let mut available: libc::c_int = 0;
        // SAFETY: output is a live pipe and ioctl writes one c_int.
        assert_eq!(
            unsafe { libc::ioctl(output.as_raw_fd(), libc::FIONREAD, &mut available) },
            0
        );
        if available == 0 {
            return false;
        }
        assert!(
            (available as usize) < REQUEST_LIMIT / 2,
            "Write fit in the pipe"
        );
        true
    });
    // Leave the pipe full; termination must not wait for the writer queue.
    drop(input);
    let mut status = None;
    wait_for(REOPEN_TIMEOUT, || {
        status = child.0.try_wait().unwrap();
        status.is_some()
    });
    assert!(status.unwrap().success());
}
