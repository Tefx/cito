use super::support::*;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::fs;

fn human() -> Value {
    serde_json::from_str(HUMAN).unwrap()
}
fn enroll(f: &Fixture, meta: Value) -> Value {
    if meta["expected_harness"] == "human" {
        let (status, result) = f.action(json!({"op":"set_human_device","attach":true}));
        assert_eq!(status, 200, "{result}");
        return result;
    }
    f.tool(
        "cito_listen",
        json!({"about":"Native receiver","scope":"workspace"}),
        meta,
    )
}
// Human sends cross the real UI authority boundary, never MCP caller metadata.
fn send_human_result(f: &Fixture, mut args: Value) -> Value {
    args["op"] = json!("send_signal");
    let (status, mut result) = f.action(args);
    result["http_status"] = json!(status);
    result
}
fn send_human(f: &Fixture, args: Value) -> Value {
    let result = send_human_result(f, args);
    assert_eq!(result["http_status"], 200, "{result}");
    result
}
fn rpc(p: u16, op: &str, params: Value) -> Value {
    let mut v = params;
    v["op"] = json!(op);
    let (s, r) = http(p, "/v1/rpc", Some(&v));
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["ok"], true, "{r}");
    r["result"].clone()
}

fn cli_pty_output(f: &Fixture, width: &str, args: &[&str]) -> (bool, String, String) {
    // Give stdout a terminal while keeping stderr separately piped.
    let pty = r#"
import fcntl, os, select, struct, subprocess, sys, termios
master, slave = os.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, int(sys.argv[1]), 0, 0))
    with subprocess.Popen(sys.argv[2:], stdin=subprocess.DEVNULL, stdout=slave) as child:
        # On macOS, closing the last slave can discard unread master output.
        # Observe exit before checking for an empty master so late writes aren't lost.
        while True:
            rc = child.poll()
            readable, _, _ = select.select([master], [], [], 0.1 if rc is None else 0)
            if readable:
                sys.stdout.buffer.write(os.read(master, 8192))
            elif rc is not None:
                break
finally:
    os.close(slave)
    os.close(master)
sys.stdout.buffer.flush()
sys.exit(rc)
"#;
    let mut wrapped_args = vec!["-c", pty, width, NATIVE];
    wrapped_args.extend_from_slice(args);
    f.command("python3", &wrapped_args, "")
}

mod config_and_hubs;
mod discovery_and_setup;
mod human_and_channels;
mod mcp_and_inbox;
