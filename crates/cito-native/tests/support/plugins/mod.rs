use super::support::*;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
};

mod antigravity;
mod claude;
mod codex;

pub use antigravity::{
    antigravity_db, antigravity_insert, AntigravityMock, ConnectReply, ANTIGRAVITY,
};

/// Launch a PTY-backed harness that prints `ready` after startup.
pub(super) fn spawn_ready_harness(
    f: &Fixture,
    bin: &str,
    args: &[&str],
    extra: &[(&str, &str)],
) -> usize {
    let process = spawn_interactive(f, bin, args, extra);
    wait(|| f.output(process, false).contains("ready"));
    process
}

/// Give a signed system executable a fixture process identity without opening a GUI.
pub(super) fn spawn_named_cat(f: &Fixture, argv0: &str) -> usize {
    let process = f.spawn(
        "/bin/bash",
        &["-c", "exec -a \"$1\" /bin/cat", "launch", argv0],
        &[],
    );
    f.send_raw(process, b"ready\n");
    wait(|| f.output(process, false).contains("ready"));
    process
}

/// Exercise plugin ancestry lookup with a shell PID, not the harness PID.
fn resolve_from_shell(f: &Fixture, bin: &str, harness: &[&str], cwd: &std::path::Path) -> Value {
    let child = r#"/bin/sh -c 'echo $$; read line'; exit $?"#;
    let launch = r#"exec -a "$2" /bin/bash -c "$1" shell "${@:3}""#;
    let args = [&["-c", launch, "launch", child][..], harness].concat();
    let parent = f.spawn("/bin/bash", &args, &[]);
    wait(|| !f.output(parent, false).is_empty());
    let pid = f.output(parent, false).trim().parse().unwrap();
    assert_eq!(
        cito_native::support::process_parent(pid),
        Some(f.pid(parent))
    );
    let reply = f.plugin(
        bin,
        json!({"op":"resolve_caller","cli_cmd":"send","http_client_pid":pid,"cwd":cwd}),
    );
    f.stop(parent);
    reply
}

pub(super) fn wait_for_connection(listener: &impl std::os::fd::AsRawFd) {
    assert!(
        cito_native::support::poll_until(
            &mut [libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0
            }],
            Some(Instant::now() + Duration::from_secs(3))
        )
        .unwrap(),
        "Connection timed out"
    );
}

pub(super) fn bridge_request(listener: &UnixListener) -> (std::os::unix::net::UnixStream, Value) {
    wait_for_connection(listener);
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    (stream, serde_json::from_str(&line).unwrap())
}

// Hold individual health responses to put real stdio clients on opposite sides
// of a handover, without relying on overlapping process startup timings.
fn health_probe(listener: &std::net::TcpListener) -> std::net::TcpStream {
    wait_for_connection(listener);
    let (stream, _) = listener.accept().unwrap();
    assert_eq!(
        read_mock_request(&stream).unwrap().line,
        "GET /health HTTP/1.1"
    );
    stream
}

fn reply_health(mut connection: std::net::TcpStream, body: &Value) {
    reply_mock_http(
        &mut connection,
        "200 OK",
        "application/json",
        body.to_string().as_bytes(),
    )
    .unwrap();
}

fn assert_clients_ready(f: &Fixture, callers: [usize; 2]) {
    for client in callers {
        f.send(
            client,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        );
        wait(|| {
            assert!(!f.exited(client), "{}", f.output(client, true));
            !f.frames(client).is_empty()
        });
        assert_eq!(
            f.frames(client)[0]["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
    }
}

// Read only the caller's children. Enumerating the whole user process table
// can burn the child's health deadline on a busy host.
fn startup_child(parent: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut child: libc::pid_t = 0;
        let bytes = std::mem::size_of_val(&child) as libc::c_int;
        // SAFETY: The kernel receives a writable slot of exactly `bytes` bytes.
        let count = unsafe {
            libc::proc_listchildpids(
                parent as libc::pid_t,
                (&mut child as *mut libc::pid_t).cast(),
                bytes,
            )
        };
        (count > 0 && child > 0).then_some(child as u32)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // The stdio caller starts its losing daemon on the main thread.
        fs::read_to_string(format!("/proc/{parent}/task/{parent}/children"))
            .ok()?
            .split_ascii_whitespace()
            .next()?
            .parse()
            .ok()
    }
}

#[test]
fn cold_start_client_waits_for_peer_after_its_daemon_loses_the_owner_lock() {
    use std::os::fd::AsRawFd;
    let (f, endpoint) = Fixture::new_with_endpoint(json!({}));
    let lock = fs::File::create(f.state.join("daemon.lock")).unwrap();
    let caller = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    reply_health(health_probe(&endpoint), &Value::Null);
    // Capture the child as soon as it starts, while the health listener is
    // still withholding replies. Waiting for both probes first can consume
    // the child's entire health deadline under parallel test load.
    let parent = f.pid(caller);
    let mut exited = None;
    wait(|| {
        exited =
            startup_child(parent).and_then(|pid| cito_native::support::child_exit_fd(pid).ok());
        exited.is_some()
    });
    let exited = exited.unwrap();
    // Acquire after the client's owner preflight but before the daemon's own attempt.
    lock.try_lock().unwrap();
    for _ in 0..2 {
        reply_health(health_probe(&endpoint), &Value::Null);
    }
    assert!(cito_native::support::poll_until(
        &mut [libc::pollfd {
            fd: exited.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0
        }],
        Some(Instant::now() + Duration::from_secs(2))
    )
    .unwrap());
    reply_health(health_probe(&endpoint), &Value::Null);
    drop(endpoint);
    drop(lock);
    let winner = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    assert_clients_ready(&f, [caller, winner]);
}

#[test]
fn concurrent_stale_handover_keeps_the_peers_current_daemon() {
    let (f, endpoint) = Fixture::new_with_endpoint(json!({}));
    // Advertise a stale version through the scripted health endpoint, but use a
    // real daemon of the same installation for the process provenance check.
    let stale_port = port();
    let stale = f.spawn(
        NATIVE,
        &["daemon"],
        &[("CITO_DAEMON_PORT", &stale_port.to_string())],
    );
    wait(|| {
        try_http(stale_port, "/health", None).is_ok_and(|(_, health)| health["pid"] == f.pid(stale))
    });
    let health = json!({"ok":true,"pid":f.pid(stale),"stateDir":f.state,"version":"0.0.0"});
    let caller = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    reply_health(health_probe(&endpoint), &health);
    let revalidation = health_probe(&endpoint);
    let winner = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    reply_health(health_probe(&endpoint), &health);
    let final_stale = health_probe(&endpoint);
    drop(endpoint);
    reply_health(final_stale, &health);
    wait(|| f.exited(stale));
    wait(|| std::net::TcpStream::connect(("127.0.0.1", f.port)).is_ok());
    let (_, current) = http(f.port, "/health", None);
    assert_eq!(current["version"], env!("CARGO_PKG_VERSION"));
    assert_ne!(current["pid"], health["pid"]);
    reply_health(revalidation, &current);
    assert_clients_ready(&f, [caller, winner]);
    assert_eq!(http(f.port, "/health", None).1["pid"], current["pid"]);
}

pub(super) fn spawn_hook_parent(f: &Fixture, extra: &[(&str, &str)]) -> usize {
    let app = f.dir.join("claude.mjs");
    fs::write(&app, r#"import fs from 'node:fs';import {spawnSync} from 'node:child_process';import {join} from 'node:path';
const dir=process.env.CITO_STATE_DIR;
if(process.argv[2]==='child') {
 const result=spawnSync(process.env.TEST_HOOK,[],{input:process.argv[3],env:process.env,encoding:'utf8'});
 process.stdout.write(result.stdout);process.stderr.write(result.stderr);process.exit(result.status);
}
// The request survives a delayed parent. Poll the atomically published file;
// directory change notifications can coalesce or omit its rename.
const path=join(dir,`hook-request-${process.pid}`);
setInterval(()=>{
 if(!fs.existsSync(path))return;
 const req=JSON.parse(fs.readFileSync(path));fs.unlinkSync(path);
 const input=JSON.stringify(req.input);
 const env={...process.env,CITO_ENDPOINT_PID:String(process.pid)};
 const options={input,env,encoding:'utf8'};
 const result=req.mode==='deep'
   ? spawnSync(process.execPath,[process.argv[1],'child',input],options)
   : req.mode==='helper'
     ? spawnSync('python3',['-c','import os,subprocess,sys; r=subprocess.run([os.environ["TEST_HOOK"]],input=sys.stdin.buffer.read(),capture_output=True);sys.stdout.buffer.write(r.stdout);sys.stderr.buffer.write(r.stderr)',],options)
     : req.mode==='nested-shell'
       ? spawnSync('/bin/sh',['-c','sh -c \'"$TEST_HOOK"; status=$?; exit "$status"\'; status=$?; exit "$status"'],options)
       : req.mode==='shell'
         ? spawnSync('/bin/sh',['-c','"$TEST_HOOK"; status=$?; exit "$status"'],options)
         : spawnSync(process.env.TEST_HOOK,[],options);
 const resultPath=join(dir,`hook-result-${process.pid}`), temporary=resultPath+'.tmp';
 fs.writeFileSync(temporary,JSON.stringify({out:result.stdout,err:result.stderr}));fs.renameSync(temporary,resultPath);
},10);
console.log('ready');
"#).unwrap();
    let mut env = vec![("TEST_HOOK", HOOK)];
    env.extend_from_slice(extra);
    let parent = spawn_interactive(f, "node", &[app.to_str().unwrap()], &env);
    wait(|| f.output(parent, false).contains("ready"));
    parent
}
pub(super) fn hook_from_parent(f: &Fixture, parent: usize, input: Value, mode: &str) -> Value {
    let pid = f.pid(parent);
    let result = f.state.join(format!("hook-result-{pid}"));
    let _ = fs::remove_file(&result);
    cito_native::support::atomic_write(
        &f.state.join(format!("hook-request-{pid}")),
        json!({"input":input,"mode":mode}).to_string().as_bytes(),
    )
    .unwrap();
    wait(|| {
        assert!(
            !f.exited(parent),
            "Hook parent exited: {}",
            f.output(parent, true)
        );
        result.exists()
    });
    read_json(result)
}
pub(super) fn parent_hook(f: &Fixture, parent: usize, input: Value) -> Value {
    let result = hook_from_parent(f, parent, input, "direct");
    assert_eq!(result["err"], "", "{result}");
    serde_json::from_str(result["out"].as_str().unwrap()).unwrap()
}

#[test]
fn stale_ancestor_sockets_do_not_hide_interactive_harnesses_but_live_bridges_do() {
    let _discovery = discovery_serial();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let mut f = Fixture::new(json!({}));
        f.env.remove("CITO_PI_ALLOW_HEADLESS_DISCOVERY");
        f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
        let app = f.dir.join(format!("{id}.mjs"));
        fs::write(&app, "console.log('child ready'); setInterval(()=>{},1000)").unwrap();
        let code = r#"import os,sys,subprocess,socket,threading,json,pathlib
state=pathlib.Path(os.environ['CITO_STATE_DIR'])
path=state/'sockets'/f'{sys.argv[2]}-pid-{os.getpid()}.sock'
path.parent.mkdir(parents=True,exist_ok=True);path.write_text('stale')
m,s=os.openpty()
child=subprocess.Popen(['node',sys.argv[1]],stdin=s)
os.close(s)
print(json.dumps({'parent':os.getpid(),'child':child.pid}),flush=True)
try:
 while not (state/'activate').exists(): threading.Event().wait(.01)
 path.unlink();server=socket.socket(socket.AF_UNIX);server.bind(str(path));server.listen()
 print(json.dumps({'live':True}),flush=True)
 while True:
  conn,_=server.accept()
  with conn:
   conn.recv(4096);conn.sendall(b'{"ok":true}\n')
finally:
 child.terminate();child.wait();os.close(m)
"#;
        let owner = f.spawn("python3", &["-c", code, app.to_str().unwrap(), id], &[]);
        wait(|| {
            f.frames(owner).iter().any(|row| row["child"].is_u64())
                && f.output(owner, false).contains("child ready")
        });
        let child = f
            .frames(owner)
            .into_iter()
            .find(|row| row["child"].is_u64())
            .unwrap()["child"]
            .as_u64()
            .unwrap();
        if id == "pi" {
            assert_eq!(f.plugin(bin, json!({"op":"setup_apply"}))["ok"], true);
        } else {
            let sidecar = f.spawn(CLAUDE, &[], &[]);
            f.send(sidecar,json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":child,"cwd":"/repo"}));
            wait(|| f.frames_for(sidecar, "ready").next().is_some());
        }
        let discovered = f.plugin(bin, json!({"op":"discover_sessions","endpoint_pid":child}));
        assert!(
            discovered["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["endpoint_pid"] == child),
            "{discovered}"
        );
        fs::write(f.state.join("activate"), "").unwrap();
        wait(|| f.frames(owner).iter().any(|row| row["live"] == true));
        let discovered = f.plugin(bin, json!({"op":"discover_sessions","endpoint_pid":child}));
        assert!(
            discovered["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["endpoint_pid"] != child),
            "{discovered}"
        );
    }
}

#[test]
fn pi_discovery_excludes_a_child_below_a_different_harness() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let child_app = f.dir.join("pi.mjs");
    fs::write(&child_app, r#"import fs from 'node:fs';import net from 'node:net';
const dir=process.env.CITO_STATE_DIR+'/sockets';fs.mkdirSync(dir,{recursive:true});
net.createServer(c=>c.once('data',()=>c.end(JSON.stringify({ok:true,session_id:'nested-session',cwd:'/repo',pi_pid:process.pid})+'\n')))
.listen(dir+'/pi-pid-'+process.pid+'.sock',()=>console.log('ready'));
"#).unwrap();
    let parent_app = f.dir.join("claude.mjs");
    fs::write(
        &parent_app,
        r#"import {spawn} from 'node:child_process';
const child=spawn(process.execPath,[process.argv[2]],{stdio:'inherit'});
console.log(JSON.stringify({child:child.pid}));
process.on('SIGTERM',()=>{child.kill();process.exit()});
"#,
    )
    .unwrap();
    let parent = spawn_interactive(
        &f,
        "node",
        &[parent_app.to_str().unwrap(), child_app.to_str().unwrap()],
        &[],
    );
    wait(|| f.output(parent, false).contains("ready"));
    let child = f
        .frames(parent)
        .into_iter()
        .find_map(|row| row["child"].as_u64())
        .unwrap();
    let direct = f.plugin(PI, json!({"op":"resolve_caller","endpoint_pid":child}));
    assert_eq!(direct["caller"]["session_id"], "nested-session", "{direct}");
    let discovered = f.plugin(PI, json!({"op":"discover_sessions"}));
    assert_eq!(discovered["sessions"], json!([]), "{discovered}");
}

#[test]
fn inherited_controlling_terminal_does_not_enroll_headless_descendants() {
    let _discovery = discovery_serial();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE), ("codex", CODEX)] {
        let mut f = Fixture::new(json!({}));
        f.env.remove("CITO_PI_ALLOW_HEADLESS_DISCOVERY");
        f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
        let app = f.dir.join(format!("{id}.mjs"));
        fs::write(
            &app,
            r#"import {spawn} from 'node:child_process';
if(process.argv[2]==='child') { setInterval(()=>{},1000); }
else {
 const child=spawn(process.execPath,[process.argv[1],'child'],{stdio:['ignore','ignore','ignore']});
 console.log(JSON.stringify({parent_pid:process.pid,child_pid:child.pid}));
 process.on('SIGTERM',()=>{child.kill();process.exit()});
 setInterval(()=>{},1000);
}"#,
        )
        .unwrap();
        let launcher = r#"import os,sys,signal,subprocess,fcntl,termios
master,slave=os.openpty()
def attach(): fcntl.ioctl(0,termios.TIOCSCTTY,0)
p=subprocess.Popen(['node',sys.argv[1]],stdin=slave,stdout=sys.stdout,stderr=sys.stderr,start_new_session=True,preexec_fn=attach)
os.close(slave)
def stop(*args): raise SystemExit
signal.signal(signal.SIGTERM,stop)
try: sys.stdin.buffer.read()
finally:
 try: os.killpg(p.pid,signal.SIGTERM)
 except ProcessLookupError: pass
 p.wait()
 os.close(master)
"#;
        let owner = f.spawn("python3", &["-c", launcher, app.to_str().unwrap()], &[]);
        wait(|| f.frames(owner).iter().any(|row| row["child_pid"].is_u64()));
        let frame = f.frames(owner)[0].clone();
        let parent = frame["parent_pid"].as_u64().unwrap() as u32;
        let child = frame["child_pid"].as_u64().unwrap() as u32;
        assert!(cito_native::support::process_has_tty(parent));
        assert!(!cito_native::support::process_has_tty(child));
        assert!(cito_native::support::has_harness_ancestor(
            child,
            |pid, _| pid == parent
        ));
        assert_eq!(
            cito_native::support::enclosing_endpoint_pid(Some(parent), child),
            child
        );
        if id == "pi" {
            assert_eq!(f.plugin(bin, json!({"op":"setup_apply"}))["ok"], true);
        }
        let discovered = f.plugin(bin, json!({"op":"discover_sessions","endpoint_pid":child}));
        assert_eq!(discovered["ok"], true, "{discovered}");
        assert!(discovered["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["endpoint_pid"] != child));
        if id == "claude" {
            let sidecar = f.spawn(CLAUDE, &[], &[]);
            f.send(sidecar,json!({"op":"stdio_sidecar","endpoint_pid":child,"state_dir":f.state,"env":f.env,"cwd":f.dir}));
            wait(|| f.exited(sidecar));
            assert!(!f
                .state
                .join(format!("sockets/claude-pid-{child}.sock"))
                .exists());
        }
        f.eof(owner);
        wait(|| f.exited(owner));
        f.stop(owner);
    }
}

#[test]
fn live_bridge_rejections_survive_identification_and_wake() {
    let f = Fixture::new(json!({}));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let script = f.dir.join(format!("{id}.mjs"));
        fs::write(&script, "console.log('ready'); setInterval(()=>{},1000)").unwrap();
        let process = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
        wait(|| f.output(process, false).contains("ready"));
        let endpoint = f.pid(process);
        let path = f.state.join(format!("sockets/{id}-pid-{endpoint}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let count = if id == "pi" { 5 } else { 2 };
            for index in 0..count {
                let (mut stream, _) = bridge_request(&listener);
                let response = if index == 4 {
                    json!({"ok":true})
                } else {
                    json!({"ok":false,"error_code":"BRIDGE_REJECTED","message":"Session is unavailable"})
                };
                writeln!(stream, "{response}").unwrap();
            }
            count
        });
        let identify=f.plugin(bin,json!({"op":"verify","endpoint_pid":endpoint,"session_id":"session","cached_caller":{},"meta":{}}));
        let wake = f.plugin(
            bin,
            json!({"op":"wake","endpoint_pid":endpoint,"session_id":"session","batch_id":"bridge-rejection","text":"hello"}),
        );
        if id == "pi" {
            assert_eq!(
                identify["error_code"], "PI_BRIDGE_UNAVAILABLE",
                "{identify}"
            );
            let resolve = f.plugin(bin, json!({"op":"resolve_caller","endpoint_pid":endpoint}));
            assert_eq!(resolve["error_code"], "PI_BRIDGE_UNAVAILABLE", "{resolve}");
            assert!(resolve["message"]
                .as_str()
                .unwrap()
                .contains("Session is unavailable"));
            let probe = f.plugin(bin, json!({"op":"probe","endpoint_pid":endpoint}));
            assert_eq!(probe["status"], "transient_error", "{probe}");
            assert!(probe["reason"]
                .as_str()
                .unwrap()
                .contains("Session is unavailable"));
            let closed = f.plugin(bin, json!({"op":"probe","endpoint_pid":endpoint}));
            assert_eq!(closed["status"], "closed_definitive", "{closed}");
        }
        assert_eq!(server.join().unwrap(), if id == "pi" { 5 } else { 2 });
        f.stop(process);
        fs::remove_file(path).unwrap();
        assert_eq!(identify["ok"], false, "{id}: {identify}");
        assert!(
            identify.to_string().contains("Session is unavailable"),
            "{id}: {identify}"
        );
        assert_eq!(wake["outcome"], "driver_unavailable", "{id}: {wake}");
        assert!(
            wake["reason"]
                .as_str()
                .unwrap()
                .contains("Session is unavailable"),
            "{id}: {wake}"
        );
    }
}
#[test]
fn session_activity_discovers_slow_cached_bridges_within_its_provider_budget() {
    use cito_native::{
        core::{session_activity::SessionActivity, state::LocalState},
        plugins::{parse_manifest_dir, LoadedPlugins, NativeConfig},
    };
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let f = Fixture::new(json!({}));
        fs::create_dir_all(f.state.join("sockets")).unwrap();
        let script = f.dir.join(format!("{id}.mjs"));
        fs::write(&script, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
        let mut endpoints = Vec::new();
        // Nine endpoints used to put the first two stalled bridges in one
        // static chunk, exceeding the 1500 ms provider deadline.
        for index in 0..9 {
            let process = if id == "claude" {
                spawn_hook_parent(&f, &[])
            } else {
                spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[])
            };
            wait(|| f.output(process, false).contains("ready"));
            let pid = f.pid(process);
            if id == "claude" {
                parent_hook(
                    &f,
                    process,
                    json!({"hook_event_name":"SessionStart","session_id":format!("session-{index}"),"cwd":"/repo"}),
                );
            }
            let path = f.state.join(format!("sockets/{id}-pid-{pid}.sock"));
            let listener = UnixListener::bind(path).unwrap();
            listener.set_nonblocking(true).unwrap();
            endpoints.push((index, listener));
        }
        let mut plugin = parse_manifest_dir(&root().join("plugins").join(id), true).unwrap();
        // The real provider subprocess receives the fixture's clean environment.
        plugin.command = std::iter::once("/usr/bin/env".to_owned())
            .chain(std::iter::once("-i".to_owned()))
            .chain(f.env.iter().map(|(key, value)| format!("{key}={value}")))
            .chain(std::iter::once(bin.to_owned()))
            .collect();
        let plugins = LoadedPlugins {
            plugins: vec![plugin],
            rejected_ids: Default::default(),
        };
        let config = NativeConfig {
            state_dir: f.state.clone(),
            config_path: f.config.clone(),
            home_dir: f.home.clone(),
            daemon_port: f.port,
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let state = LocalState::open(&f.state).unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for (index, listener) in endpoints {
                let done = &done;
                scope.spawn(move || {
                    let until = Instant::now() + Duration::from_secs(5);
                    let mut turn = 0;
                    let mut held = Vec::new();
                    while !done.load(Ordering::Acquire) && Instant::now() < until {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                // BSD accept inherits O_NONBLOCK; the framed
                                // request must wait for bytes within its read deadline.
                                stream.set_nonblocking(false).unwrap();
                                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                                let mut line = String::new();
                                if BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).is_err() || line.is_empty() { continue; }
                                if turn > 0 && index < 3 {
                                    held.push(stream);
                                } else {
                                    writeln!(stream, "{}", json!({"ok":true,"session_id":format!("session-{index}"),
                                        "cwd":"/repo","session_name":if turn == 0 { "Cached" } else { "Healthy refreshed" },
                                        "updated_at_ms":1000 + turn})).unwrap();
                                }
                                turn += 1;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock =>
                                std::thread::sleep(Duration::from_millis(2)),
                            Err(error) => panic!("{error}"),
                        }
                    }
                });
            }
            let warm = f.plugin(bin, json!({"op":"discover_sessions"}));
            assert_eq!(warm["sessions"].as_array().unwrap().len(), 9, "{warm}");
            assert!(warm["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["process_identity"]["started_at"].is_string()));
            let mut activity = SessionActivity::new(&config, &plugins);
            let started = Instant::now();
            activity.tick(&state, &[]).unwrap();
            while activity.discovery_pending() && started.elapsed() < Duration::from_millis(1500) {
                std::thread::sleep(Duration::from_millis(5));
                activity.tick(&state, &[]).unwrap();
            }
            let elapsed = started.elapsed();
            let sessions = activity.available(&[], 1);
            let status = activity.discovery_status();
            done.store(true, Ordering::Release);
            activity.shutdown().unwrap();
            assert!(
                elapsed < Duration::from_millis(1500),
                "{id}: {elapsed:?}, {status:?}"
            );
            // Stalled callbacks may exhaust the budget while checking process
            // identity. All six healthy siblings must survive regardless.
            for index in 3..9 {
                assert!(
                    sessions.iter().any(|session| session["session_id"]
                        == format!("session-{index}")
                        && session["title"] == "Healthy refreshed"),
                    "{id}: {sessions:?}, {status:?}"
                );
            }
            for session in &sessions {
                assert!(warm["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|cached| cached["session_id"] == session["session_id"]));
                if session["title"] != "Healthy refreshed" {
                    assert_eq!(session["title"], "Cached", "{id}: {session}");
                }
            }
        });
    }
}

#[test]
fn bridge_deadline_bounds_a_trickling_response() {
    let f = Fixture::new(json!({}));
    let path = f.dir.join("bridge.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = bridge_request(&listener);
        for _ in 0..5 {
            if stream.write_all(b" ").is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let _ = stream.write_all(b"{\"ok\":true}\n");
    });
    let result = cito_native::support::socket_call(&path, &json!({"op":"identify"}));
    server.join().unwrap();
    assert_eq!(result.unwrap_err(), "Socket request timed out");
}
#[test]
fn socket_discovery_distinguishes_claude_binding_from_pi_timeout() {
    let f = Fixture::new(json!({}));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let script = f.dir.join(format!("{id}.mjs"));
        fs::write(&script, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
        let process = if id == "claude" {
            spawn_hook_parent(&f, &[])
        } else {
            spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[])
        };
        wait(|| f.output(process, false).contains("ready"));
        let pid = f.pid(process);
        let fallback = format!("claude-{pid}");
        let published = if id == "claude" {
            parent_hook(
                &f,
                process,
                json!({"hook_event_name":"SessionStart","session_id":"live-session","cwd":"/repo"}),
            );
            let aliases = f.state.join("claude/aliases");
            fs::create_dir_all(&aliases).unwrap();
            fs::write(aliases.join("live-session"), format!("{fallback}\n")).unwrap();
            fallback.as_str()
        } else {
            "live-session"
        };
        let path = f.state.join(format!("sockets/{id}-pid-{pid}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let session = published.to_owned();
        let server = std::thread::spawn(move || {
            let responses = if id == "pi" {
                &['Y', 'T', 'T', 'N', 'T'][..]
            } else {
                &['Y', 'T', 'N', 'T'][..]
            };
            for response in responses {
                let (mut stream, _) = bridge_request(&listener);
                match response {
                    'Y' => writeln!(stream,"{}",json!({"ok":true,"session_id":session,"cwd":"/repo","session_name":"Live work","updated_at_ms":1000})).unwrap(),
                    'T' => { let _ = release_rx.recv_timeout(std::time::Duration::from_secs(4)); },
                    _ => writeln!(stream,"{}",json!({"ok":false,"message":"Session closed"})).unwrap(),
                }
            }
        });
        let first = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(
            first["sessions"][0]["session_id"], published,
            "{id}: {first}"
        );
        let slow = f.plugin(bin, json!({"op":"discover_sessions"}));
        release_tx.send(()).unwrap();
        assert_eq!(slow["ok"], true, "{id}: {slow}");
        if id == "pi" {
            assert_eq!(slow["sessions"], json!([]), "No fresh Pi identity: {slow}");
            let probe = f.plugin(
                bin,
                json!({"op":"probe","endpoint_pid":pid,"session_id":published}),
            );
            release_tx.send(()).unwrap();
            assert_eq!(probe["status"], "transient_error", "{probe}");
            assert_eq!(probe["reason"], "Socket request timed out");
            assert!(probe.get("current_session_id").is_none(), "{probe}");
        } else {
            assert_eq!(slow["sessions"][0]["session_id"], published, "{id}: {slow}");
            assert_eq!(slow["sessions"][0]["updated_at_ms"], 1000);
            assert_ne!(slow["sessions"][0]["needs_reload"], true);
        }
        let rejected = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(
            rejected["sessions"],
            json!([]),
            "A responding rejection must supersede cached identity: {rejected}"
        );
        assert!(!f.state.join(format!("{id}/endpoints/{pid}.json")).exists());
        let after_rejection = f.plugin(bin, json!({"op":"discover_sessions"}));
        release_tx.send(()).unwrap();
        assert_eq!(after_rejection["sessions"], json!([]), "{after_rejection}");
        server.join().unwrap();
        fs::remove_file(path).unwrap();
        f.stop(process);
    }
}

#[test]
fn pi_legacy_endpoint_timeout_cannot_authorize_cached_session() {
    let f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); process.stdin.resume();").unwrap();
    let process = f.spawn("node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let pid = f.pid(process);
    let identity = cito_native::support::process_identity(pid).unwrap();
    let endpoints = f.state.join("pi/endpoints");
    let sockets = f.state.join("sockets");
    let sessions = f.home.join(".pi/agent/sessions/--repo--");
    for path in [&endpoints, &sockets, &sessions] {
        fs::create_dir_all(path).unwrap();
    }
    let cache_path = endpoints.join(format!("{pid}.json"));
    let legacy = json!({"identity":identity,"session":{
        "ok":true,"session_id":"active-session","cwd":"/repo","session_name":"Cached title",
        "badge":"Waiting (2)","about":"Private note"
    }});
    let mut legacy_outer = legacy.clone();
    legacy_outer["cache_version"] = json!(2);
    let mut legacy_both = legacy_outer.clone();
    legacy_both["session"]["about_version"] = json!(2);
    let historical = [legacy, legacy_outer, legacy_both];
    let ops = ["resolve_caller", "verify"];
    // A matching transcript proves the historical session existed, not that
    // the process still has it open.
    fs::write(
        sessions.join("active.jsonl"),
        format!(
            "{}\n",
            json!({"type":"session","id":"active-session","cwd":"/repo"})
        ),
    )
    .unwrap();
    let listener = UnixListener::bind(sockets.join(format!("pi-pid-{pid}.sock"))).unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let request_count = historical.len() * ops.len();
    let server = std::thread::spawn(move || {
        for _ in 0..request_count {
            let (_stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        }
    });
    for cache in &historical {
        for op in ops {
            // Seed independently: neither operation may see a prior repair.
            fs::write(&cache_path, cache.to_string()).unwrap();
            let result = f.plugin(
                PI,
                json!({"op":op,"endpoint_pid":pid,"_meta":{"expected_session_id":"active-session"}}),
            );
            release_tx.send(()).unwrap();
            assert_eq!(
                result["error_code"], "PI_BRIDGE_UNAVAILABLE",
                "{op}: {result}"
            );
            assert_eq!(
                read_json(&cache_path),
                *cache,
                "A timeout must not republish a cached response"
            );
        }
    }
    server.join().unwrap();
}

#[test]
fn pi_unversioned_identify_does_not_publish_an_unverified_about() {
    let f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); process.stdin.resume();").unwrap();
    let process = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let pid = f.pid(process);
    let sockets = f.state.join("sockets");
    fs::create_dir_all(&sockets).unwrap();
    let listener = UnixListener::bind(sockets.join(format!("pi-pid-{pid}.sock"))).unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            writeln!(
                stream,
                "{}",
                json!({"ok":true,"session_id":"active-session","cwd":"/repo","session_name":"Work","about":"Private note"})
            )
            .unwrap();
            let (_stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        }
    });
    let resolve = || f.plugin(PI, json!({"op":"resolve_caller","endpoint_pid":pid}));
    let cache_path = f.state.join(format!("pi/endpoints/{pid}.json"));
    for discover in [false, true] {
        let live = if discover {
            f.plugin(PI, json!({"op":"discover_sessions"}))["sessions"][0].clone()
        } else {
            resolve()["caller"].clone()
        };
        let published: Value = read_json(&cache_path);
        let cached = resolve();
        release_tx.send(()).unwrap();
        assert!(published.get("cache_version").is_none(), "{published}");
        assert_eq!(published["session"]["about_version"], 3);
        assert_eq!(cached["error_code"], "PI_BRIDGE_UNAVAILABLE", "{cached}");
        for session in [&live, &published["session"]] {
            assert_eq!(session["session_id"], "active-session", "{session}");
            assert_eq!(session.get("about"), Some(&Value::Null), "{session}");
        }
        fs::remove_file(&cache_path).unwrap();
    }
    server.join().unwrap();
}

#[test]
fn u2_live_process_discovery_is_configured_owned_and_collision_safe() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    // The nested worker needs the same short scratch root, not the outer
    // fixture directory, to keep its Unix sockets under the platform limit.
    f.env.insert(
        "CITO_TEST_SCRATCH_DIR".into(),
        f.dir.parent().unwrap().display().to_string(),
    );
    // This case asserts the entire set of discovered descendants, not only the
    // PIDs it owns. Give it a launcher tree separate from parallel Pi fixtures.
    let executable = std::env::current_exe().unwrap();
    let (ok, out, err) = f.command(
        executable.to_str().unwrap(),
        &[
            "--ignored",
            "--exact",
            "plugins::u2_live_process_discovery_worker",
        ],
        "",
    );
    assert!(ok && out.contains("1 passed"), "{out}\n{err}");
}

#[test]
#[ignore = "invoked under a dedicated process-discovery root"]
fn u2_live_process_discovery_worker() {
    let mut f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(
        &script,
        "console.log('ready'); setInterval(() => {}, 1000);",
    )
    .unwrap();
    let first = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    let second = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(first, false).contains("ready") && f.output(second, false).contains("ready"));
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let encoded = format!(
        "--{}--",
        cwd.to_str()
            .unwrap()
            .trim_start_matches('/')
            .replace('/', "-")
    );
    let sessions = f.home.join(".pi/agent/sessions").join(encoded);
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("latest.jsonl"),
        "{\"type\":\"session\",\"id\":\"live-session\",\"name\":\"Live work\"}\n",
    )
    .unwrap();
    let discover = |f: &Fixture| f.plugin(PI, json!({"op":"discover_sessions"}));
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    assert_eq!(
        discover(&f)["sessions"],
        json!([]),
        "fixture disables ambient process discovery"
    );
    f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
    let found = discover(&f);
    let own: Vec<_> = found["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| {
            [u64::from(f.pid(first)), u64::from(f.pid(second))]
                .contains(&v["endpoint_pid"].as_u64().unwrap())
        })
        .collect();
    assert_eq!(own.len(), 2, "{found}");
    assert_eq!(
        found["sessions"].as_array().unwrap().len(),
        own.len(),
        "Discovery must stay within the fixture launcher's process tree"
    );
    assert_ne!(own[0]["session_id"], own[1]["session_id"]);
    assert!(
        own.iter().all(|v| v["session_id"] != "live-session"),
        "A shared CWD does not establish transcript ownership"
    );
    assert!(own
        .iter()
        .all(|v| v["session_id"] == format!("pid-{}", v["endpoint_pid"])));
    for row in own {
        let resolved = f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":row["endpoint_pid"],"cwd":cwd}),
        );
        assert_eq!(resolved["ok"], true, "{resolved}");
        // Caller resolution scans the same complete candidate set before selecting a PID.
        assert_eq!(resolved["caller"]["session_id"], row["session_id"]);
        let probe = f.plugin(
            PI,
            json!({"op":"probe","endpoint_pid":row["endpoint_pid"],"session_id":row["session_id"]}),
        );
        assert_eq!(probe["status"], "alive", "{probe}");
    }
    // One failed bridge cannot discard healthy endpoint discovery. Probes still
    // report that individual endpoint's transport failure as transient.
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    let claude = spawn_hook_parent(&f, &[]);
    for (id, bin, process) in [("pi", PI, first), ("claude", CLAUDE, claude)] {
        let live = f
            .state
            .join(format!("sockets/{id}-pid-{}.sock", f.pid(process)));
        drop(UnixListener::bind(&live).unwrap());
        let failed = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(failed["ok"], true, "{id}: {failed}");
        assert!(failed["sessions"].is_array());
        if id == "pi" {
            for process in [first, second] {
                assert!(
                    failed["sessions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|s| s["endpoint_pid"] == f.pid(process)),
                    "{failed}"
                );
            }
            let process_only = f.plugin(
                PI,
                json!({"op":"resolve_caller","endpoint_pid":f.pid(first),"cwd":cwd}),
            );
            assert_eq!(
                process_only["caller"]["session_id"],
                format!("pid-{}", f.pid(first))
            );
        }
        if id == "pi" {
            f.env.insert("CITO_PI_REQUIRE_BRIDGE".into(), "1".into());
            let probe = f.plugin(
                PI,
                json!({"op":"probe","endpoint_pid":f.pid(first),"session_id":"live-session"}),
            );
            assert_eq!(probe["status"], "transient_error", "{probe}");
            f.env.remove("CITO_PI_REQUIRE_BRIDGE");
        }
        fs::remove_file(&live).unwrap();
        let listener = UnixListener::bind(&live).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            stream.write_all(b"{\"ok\":false,\"error\":\"DELIVERY_FAILED\",\"message\":\"Cannot persist bridge identity\"}\n").unwrap();
        });
        let rejected = f.plugin(bin, json!({"op":"discover_sessions"}));
        server.join().unwrap();
        assert_eq!(rejected["ok"], true, "{id}: {rejected}");
        assert!(rejected["sessions"].is_array());
        if id == "pi" {
            assert!(rejected["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["endpoint_pid"] == f.pid(second)));
        }
        fs::remove_file(live).unwrap();
        let dead = f.state.join(format!("sockets/{id}-pid-{}.sock", i32::MAX));
        drop(UnixListener::bind(&dead).unwrap());
        let found = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(found["ok"], true, "{id}: {found}");
        fs::remove_file(dead).unwrap();
    }
    f.stop(claude);
    fs::remove_dir(f.state.join("sockets")).unwrap();
    fs::write(f.state.join("sockets"), "not a directory").unwrap();
    for bin in [PI, CLAUDE] {
        let failed = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(failed["ok"], false, "{failed}");
        assert!(failed["sessions"].is_null());
    }
    fs::remove_file(f.state.join("sockets")).unwrap();
    let settings_path = f.home.join(".pi/agent/settings.json");
    let original_settings = fs::read(&settings_path).unwrap();
    fs::write(&settings_path, "{").unwrap();
    assert_eq!(
        discover(&f)["ok"],
        false,
        "Setup inspection errors must not become empty discovery"
    );
    fs::write(settings_path, original_settings).unwrap();
    // Interactive discovery excludes background invocations, independently of caller resolution.
    let flags: &[&[&str]] = &[
        &["--mode", "rpc"],
        &["--mode", "json"],
        &["--print"],
        &["-p"],
        &["--no-session"],
        &["--version"],
        &["--help"],
    ];
    let mut background = Vec::new();
    for flags in flags {
        let mut args = vec![script.to_str().unwrap()];
        args.extend_from_slice(flags);
        let index = spawn_interactive(&f, "node", &args, &[]);
        wait(|| f.output(index, false).contains("ready"));
        background.push(index);
    }
    let interactive = discover(&f);
    assert!(interactive["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| !background
            .iter()
            .any(|index| r["endpoint_pid"] == f.pid(*index))));
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":f.pid(background[0]),"cwd":cwd})
        )["ok"],
        true
    );
    f.env.remove("CITO_PI_ALLOW_HEADLESS_DISCOVERY");
    let headless = f.spawn("node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(headless, false).contains("ready"));
    let no_tty = discover(&f);
    assert!(no_tty["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["endpoint_pid"] != f.pid(headless)));
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":f.pid(first),"cwd":cwd})
        )["ok"],
        true
    );
    f.env
        .insert("CITO_PI_ALLOW_HEADLESS_DISCOVERY".into(), "1".into());
    // Production readiness gating is distinct from the explicit process-only test mode.
    f.env.insert("CITO_PI_REQUIRE_BRIDGE".into(), "1".into());
    let gated = discover(&f);
    for p in [f.pid(first), f.pid(second)] {
        let row = gated["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["endpoint_pid"] == p)
            .unwrap();
        assert_eq!(row["needs_reload"], true);
        assert!(
            row.get("reload_hint").is_none(),
            "Copy is projected by the daemon"
        );
        assert_eq!(
            f.plugin(PI, json!({"op":"resolve_caller","endpoint_pid":p}))["ok"],
            false
        );
        assert_eq!(
            f.plugin(
                PI,
                json!({"op":"probe","endpoint_pid":p,"session_id":row["session_id"]})
            )["status"],
            "transient_error"
        );
        assert_eq!(f.plugin(PI,json!({"op":"update_badge","endpoint_pid":p,"session_id":row["session_id"],"badge":null}))["ok"],true);
    }
    let custom = f.dir.join("first/pi");
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_apply","plugin_dir":custom}))["ok"],
        true
    );
    assert!(
        discover(&f)["sessions"].as_array().unwrap().is_empty(),
        "A different registered package must not match the default source"
    );
    let custom_discovery = f.plugin(PI, json!({"op":"discover_sessions","plugin_dir":custom}));
    for pid in [f.pid(first), f.pid(second)] {
        let row = custom_discovery["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["endpoint_pid"] == pid)
            .unwrap();
        assert_eq!(row["needs_reload"], true, "{custom_discovery}");
    }
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_remove","plugin_dir":custom}))["ok"],
        true
    );
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    f.env.remove("CITO_PI_REQUIRE_BRIDGE");
    // Socket-backed identities take precedence, including when resolving a process-only PID.
    let endpoint_script = f.dir.join("endpoint.cjs");
    fs::write(&endpoint_script, include_str!("../endpoint.cjs")).unwrap();
    let socket_owner = spawn_interactive(
        &f,
        "node",
        &[endpoint_script.to_str().unwrap()],
        &[("FIXTURE_HARNESS", "pi")],
    );
    wait(|| f.frames_for(socket_owner, "ready").next().is_some());
    fs::write(
        sessions.join("latest.jsonl"),
        "{\"type\":\"session\",\"id\":\"session-a\"}\n",
    )
    .unwrap();
    for process in [first, second] {
        let response = f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":f.pid(process)}),
        );
        assert_eq!(
            response["caller"]["session_id"],
            format!("pid-{}", f.pid(process)),
            "{response}"
        );
    }
    f.stop(socket_owner);
    fs::remove_file(sessions.join("latest.jsonl")).unwrap();
    let response = f.plugin(
        PI,
        json!({"op":"resolve_caller","endpoint_pid":f.pid(first),"cwd":cwd}),
    );
    assert_eq!(
        response["caller"]["session_id"],
        format!("pid-{}", f.pid(first))
    );
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(discover(&f)["sessions"], json!([]));
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"probe","endpoint_pid":f.pid(first),"session_id":"live-session"})
        )["status"],
        "closed_definitive"
    );
}

#[test]
fn cached_fingerprint_does_not_authorize_an_unrelated_process_command() {
    let _discovery = discovery_serial();
    for (id, bin) in [("pi", PI), ("codex", CODEX), ("claude", CLAUDE)] {
        let f = Fixture::new(json!({}));
        let path = f.dir.join("unrelated.cjs");
        fs::write(&path, include_str!("../endpoint.cjs")).unwrap();
        let p = f.spawn(
            "node",
            &[path.to_str().unwrap()],
            &[("FIXTURE_HARNESS", id)],
        );
        wait(|| f.frames_for(p, "ready").next().is_some());
        if id == "codex" {
            let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite"))
                .unwrap();
            db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,updated_at INTEGER);INSERT INTO threads VALUES('session-a','/repo',0,1)",&[]).unwrap();
        }
        let mut request = json!({"op":"resolve_caller","endpoint_pid":f.pid(p),"cwd":"/repo","require_open":true});
        if id == "codex" {
            start_live_codex(&f, "session-a");
            request["_stdio"] = json!({"endpoint_pid":request["endpoint_pid"]});
            request.as_object_mut().unwrap().remove("endpoint_pid");
            request["meta"] = json!({"threadId":"session-a"});
        }
        if id == "claude" {
            let denied = f.plugin(bin, request.clone());
            assert_eq!(denied["error_code"], "SESSION_NOT_OPEN", "{denied}");
            request["require_open"] = json!(false);
        }
        let response = f.plugin(bin, request.clone());
        assert_eq!(response["ok"], true, "{response}");
        f.send(p, json!({"op":"offline"}));
        wait(|| f.frames_for(p, "offline").next().is_some());
        if id == "codex" {
            fs::remove_file(f.home.join(".codex/state_5.sqlite")).unwrap();
        }
        request["require_open"] = json!(false);
        request["cached_caller"] = response["caller"].clone();
        request["meta"] = json!({"expected_harness":id,"expected_session_id":"session-a"});
        let denied = f.plugin(bin, request);
        assert_eq!(denied["error_code"], "BINDING_REQUIRED");
        assert!(denied["message"]
            .as_str()
            .unwrap()
            .contains("process command does not match"));
    }
}
#[test]
fn bundled_manifests_omit_fields_that_do_not_apply_to_their_kind() {
    let manifest = |id: &str| read_json(root().join("plugins").join(id).join("plugin.json"));
    for id in ["antigravity", "claude", "codex", "pi"] {
        assert!(manifest(id).get("scope").is_none(), "{id}");
    }
    let manifest = manifest("telegram");
    assert_eq!(manifest["scope"], "hub");
    assert!(manifest.get("supportsBadges").is_none());
    assert!(manifest.get("cliFlag").is_none());
}

#[test]
fn harnesses_without_a_badge_surface_reject_badge_updates_and_clears() {
    let f = Fixture::new(json!({}));
    for (id, binary) in [
        ("claude", CLAUDE),
        ("codex", CODEX),
        ("antigravity", ANTIGRAVITY),
    ] {
        let manifest = read_json(root().join("plugins").join(id).join("plugin.json"));
        assert_eq!(manifest["supportsBadges"], false, "{id}");
        for badge in [json!("◉ Cito · 2"), Value::Null] {
            let reply = f.plugin(binary, json!({"op":"update_badge","endpoint_pid":std::process::id(),"session_id":"session-a","badge":badge}));
            assert_eq!(reply["ok"], false, "{id}: {reply}");
            assert_eq!(reply["error_code"], "UNSUPPORTED", "{id}: {reply}");
        }
    }
}

#[test]
fn pi_badge_clear_converges_for_missing_or_departed_bridges() {
    let (id, plugin) = ("pi", PI);
    let f = Fixture::new(json!({}));
    let app = f.dir.join(format!("{id}.mjs"));
    fs::write(&app, "console.log('ready');setInterval(()=>{},1000)").unwrap();
    let endpoint = spawn_ready_harness(&f, "node", &[app.to_str().unwrap()], &[]);
    let path = f
        .state
        .join(format!("sockets/{id}-pid-{}.sock", f.pid(endpoint)));
    let update = |badge: Value| {
        f.plugin(
            plugin,
            json!({"op":"update_badge","endpoint_pid":f.pid(endpoint),"session_id":"session-a","badge":badge}),
        )
    };

    // A process discovered before its bridge starts has nothing to clear.
    assert!(!path.exists());
    assert_eq!(update(Value::Null), json!({"ok":true}));
    assert_eq!(update(json!("badge"))["ok"], false);

    // A published bridge can lose its socket without losing its UI badge.
    let watch = f
        .state
        .join(format!("pi/endpoints/pi-pid-{}.watch", f.pid(endpoint)));
    fs::create_dir_all(watch.parent().unwrap()).unwrap();
    fs::write(&watch, "0").unwrap();
    assert_eq!(update(Value::Null)["ok"], false);
    assert_eq!(fs::read_to_string(watch).unwrap(), "1");

    fs::create_dir_all(path.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(path.exists());
    // A live endpoint's transport failure must remain retryable.
    assert_eq!(update(Value::Null)["ok"], false);
    assert!(path.exists());

    f.stop(endpoint);
    assert_eq!(update(json!("badge"))["ok"], false);
    assert!(path.exists(), "badge writes must not clean up the socket");
    assert_eq!(update(Value::Null), json!({"ok":true}));
    assert!(
        !path.exists(),
        "a departed endpoint's stale socket is removed"
    );
    assert_eq!(update(Value::Null), json!({"ok":true}));
    let unrelated = f.spawn("/bin/cat", &[], &[]);
    let stale = f
        .state
        .join(format!("sockets/{id}-pid-{}.sock", f.pid(unrelated)));
    drop(UnixListener::bind(&stale).unwrap());
    assert_eq!(f.plugin(plugin,json!({"op":"update_badge","endpoint_pid":f.pid(unrelated),"session_id":"session-a","badge":null}))["ok"],true);
    assert!(
        !stale.exists(),
        "A reused PID running another app cannot retain a badge socket"
    );
}

#[test]
fn setup_unlinks_symlinked_legacy_entries_without_removing_the_target() {
    let f = Fixture::new(json!({}));
    let legacy = f.home.join(".pi/agent/extensions/cito-bridge.ts");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let target = f.state.join("runtime/plugins/pi/cito-bridge.ts");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, &legacy).unwrap();
    let apply = |dry| f.plugin(PI, json!({"op":"setup_apply","dry_run":dry}));
    assert_eq!(apply(true)["ok"], true);
    assert_eq!(fs::read_link(&legacy).unwrap(), target);
    assert_eq!(apply(false)["ok"], true);
    assert!(fs::symlink_metadata(&legacy).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    let absent = f.state.join("plugins/pi/cito-bridge.ts");
    std::os::unix::fs::symlink(&absent, &legacy).unwrap();
    let removed = f.plugin(PI, json!({"op":"setup_remove"}));
    assert_eq!(removed["ok"], true, "{removed}");
    assert!(fs::symlink_metadata(&legacy).is_err());
    assert!(!absent.exists());

    // A symlink, directory, or regular file at the legacy name is not ownership.
    let foreign = f.dir.join("foreign/cito-bridge.ts");
    std::os::unix::fs::symlink(&foreign, &legacy).unwrap();
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(fs::read_link(&legacy).unwrap(), foreign);
    fs::remove_file(&legacy).unwrap();
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("keep"), "keep").unwrap();
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(fs::read(legacy.join("keep")).unwrap(), b"keep");
    fs::remove_dir_all(&legacy).unwrap();
    fs::write(&legacy, "export default function unrelated() {}").unwrap();
    assert_eq!(apply(false)["ok"], true);
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(
        fs::read_to_string(&legacy).unwrap(),
        "export default function unrelated() {}"
    );
}

#[test]
fn pi_package_setup_preserves_unrelated_settings_and_removes_legacy_mcp() {
    let mut f = Fixture::new(json!({}));
    let pi = f.home.join(".pi/agent");
    f.env.insert("HOME".into(), f.dir.display().to_string());
    f.env
        .insert("CITO_PI_HOME".into(), pi.display().to_string());
    fs::create_dir_all(pi.join("extensions")).unwrap();
    fs::create_dir_all(pi.join("mcp")).unwrap();
    let package = f.state.join("runtime/plugins/pi");
    let before = json!({"theme":"dark","packages":["npm:@tefx/cito","npm:other",f.state.join("plugins/pi")]});
    fs::write(pi.join("settings.json"), before.to_string()).unwrap();
    let extension = pi.join("extensions/cito-bridge.ts");
    let bridge_source = include_str!("../../../../../plugins/pi/cito-bridge.ts");
    fs::write(&extension, bridge_source).unwrap();
    let foreign = json!({"mcpServers":{"cito":{"command":"/opt/other/bin/cito-mcp","args":["serve"]},"other":{"command":"keep"}},"extra":true});
    let owned = json!({"mcpServers":{"cito":{"command":"~/state/bin/cito-mcp"},"other":{"command":"keep"}},"extra":true});
    let global = pi.join("mcp/global.mcp.json");
    fs::write(pi.join("mcp.json"), owned.to_string()).unwrap();
    fs::write(&global, foreign.to_string()).unwrap();
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_apply","dry_run":true}))["ok"],
        true
    );
    assert_eq!(read_json(pi.join("settings.json")), before);
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    let v: Value = read_json(pi.join("settings.json"));
    assert_eq!(v, json!({"theme":"dark","packages":["npm:other",package]}));
    assert!(!pi.join("extensions/cito-bridge.ts").exists());
    assert_eq!(
        read_json(pi.join("mcp.json")),
        json!({"mcpServers":{"other":{"command":"keep"}},"extra":true})
    );
    assert_eq!(fs::read_to_string(&global).unwrap(), foreign.to_string());
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert!(f.plugin(PI, json!({"op":"setup_apply"}))["actions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["status"] == "unchanged"));
    // A corrupt legacy file cannot prove ownership or stop independent cleanup.
    let malformed = "{\"mcpServers\": ";
    let non_utf8 = [0xff];
    fs::write(pi.join("mcp.json"), malformed).unwrap();
    fs::write(&global, non_utf8).unwrap();
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    fs::write(&extension, bridge_source).unwrap();
    let socket = f.state.join("sockets/pi-pid-42.sock");
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _socket = UnixListener::bind(&socket).unwrap();
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    assert!(!socket.exists());
    assert!(!extension.exists());
    assert_eq!(fs::read_to_string(pi.join("mcp.json")).unwrap(), malformed);
    let v: Value = read_json(pi.join("settings.json"));
    assert_eq!(v, json!({"theme":"dark","packages":["npm:other"]}));
    assert_eq!(fs::read(global).unwrap(), non_utf8);
}
#[test]
fn setup_uses_selected_plugin_sources_and_rejects_stale_registrations() {
    let f = Fixture::new(json!({}));
    let package = f.home.join("custom/pi");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("package.json"), "{}").unwrap();
    let settings = f.home.join(".pi/agent/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let legacy = f.state.join("plugins/pi");
    let runtime = f.state.join("runtime/plugins/pi");
    for old in [&legacy, &runtime] {
        fs::write(&settings, json!({"packages":[old,"npm:other"]}).to_string()).unwrap();
        assert_eq!(
            f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
            true
        );
        assert_eq!(
            f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":null}))["configured"],
            true
        );
        assert_eq!(
            f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":"~/custom/pi"}))["configured"],
            false
        );
    }
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_apply","plugin_dir":"~/custom/pi"}))["ok"],
        true
    );
    let configured: Value = read_json(&settings);
    assert_eq!(configured["packages"], json!(["npm:other", package]));
    let saved = fs::read(&settings).unwrap();
    let modified = settings.metadata().unwrap().modified().unwrap();
    let repeated = f.plugin(PI, json!({"op":"setup_apply","plugin_dir":"~/custom/pi"}));
    assert_eq!(repeated["ok"], true);
    assert!(repeated["actions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["status"] == "unchanged"));
    assert_eq!(fs::read(&settings).unwrap(), saved);
    assert_eq!(settings.metadata().unwrap().modified().unwrap(), modified);
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":"~/custom/pi"}))["configured"],
        true
    );
    fs::remove_file(package.join("package.json")).unwrap();
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":"~/custom/pi"}))["configured"],
        true,
        "Missing staged assets must not erase host registration"
    );
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_remove","plugin_dir":"~/custom/pi"}))["ok"],
        true
    );
    let configured: Value = read_json(settings);
    assert_eq!(configured["packages"], json!(["npm:other"]));

    let hook = f.home.join("custom/claude/bin/cito-claude-hook");
    script(&hook, "#!/bin/sh\nexit 0\n");
    assert_eq!(
        f.plugin(
            CLAUDE,
            json!({"op":"setup_apply","plugin_dir":"~/custom/claude"})
        )["ok"],
        true
    );
    let inspect = || {
        f.plugin(
            CLAUDE,
            json!({"op":"setup_inspect","plugin_dir":"~/custom/claude"}),
        )["configured"]
            .clone()
    };
    assert_eq!(inspect(), true);
    let settings = f.home.join(".claude/settings.json");
    let original: Value = read_json(&settings);
    let quote = |path: &std::path::Path| cito_native::support::shell_quote(path.to_str().unwrap());
    let bound = format!(
        "CITO_STATE_DIR={} CITO_CONFIG_PATH={} {}",
        quote(&f.state),
        quote(&f.config),
        hook.display()
    );
    for event in ["Stop", "SessionStart", "UserPromptSubmit", "SessionEnd"] {
        assert_eq!(original["hooks"][event][0]["hooks"][0]["command"], bound);
        let mut stale = original.clone();
        stale["hooks"][event][0]["hooks"][0]["command"] =
            json!(f.state.join("plugins/claude/bin/cito-claude-hook"));
        fs::write(&settings, stale.to_string()).unwrap();
        assert_eq!(inspect(), false, "{event} must reference the selected hook");
    }
    fs::write(&settings, original.to_string()).unwrap();
    fs::remove_file(&hook).unwrap();
    assert_eq!(
        inspect(),
        true,
        "Missing staged assets must not erase host registration"
    );
    assert_eq!(
        f.plugin(
            CLAUDE,
            json!({"op":"setup_remove","plugin_dir":"~/custom/claude"})
        )["ok"],
        true
    );
    let removed: Value = read_json(settings);
    assert!(removed.get("hooks").is_none());
}

#[test]
fn pi_probe_rejects_reused_pid_behind_stale_socket() {
    let f = Fixture::new(json!({}));
    let process = spawn_interactive(
        &f,
        "node",
        &["-e", "console.log('ready'); setInterval(()=>{},1000)"],
        &[],
    );
    wait(|| f.output(process, false).contains("ready"));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    fs::write(
        f.state
            .join(format!("sockets/pi-pid-{}.sock", f.pid(process))),
        "stale socket",
    )
    .unwrap();
    let response = f.plugin(
        PI,
        json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":"session-a"}),
    );
    assert_eq!(response["status"], "closed_definitive", "{response}");
    f.stop(process);
}
#[test]
fn pi_missing_socket_nudges_its_sentinel_and_pending_wakes_are_retryable() {
    let f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); process.stdin.resume();").unwrap();
    let process = f.spawn("node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let pid = f.pid(process);
    let sentinel = f.state.join(format!("pi/endpoints/pi-pid-{pid}.watch"));
    let path = f.state.join(format!("sockets/pi-pid-{pid}.sock"));
    fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for request in [
        json!({"op":"discover_sessions"}),
        json!({"op":"resolve_caller","endpoint_pid":pid}),
    ] {
        fs::write(&sentinel, "0").unwrap();
        let _ = f.plugin(PI, request);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "1");
    }
    fs::write(&sentinel, "0").unwrap();
    let watcher = std::thread::spawn({
        let path = path.clone();
        move || {
            wait(|| fs::read_to_string(&sentinel).is_ok_and(|text| text == "1"));
            let listener = UnixListener::bind(path).unwrap();
            for reply in [
                json!({"ok":true,"delivered":false,"delivered_unconfirmed":true}),
                json!({"ok":true,"delivered":true}),
                json!({"ok":true,"delivered":true,"persisted_batch_id":"batch-a"}),
            ] {
                let (mut stream, request) = bridge_request(&listener);
                assert_eq!(request["op"], "deliver");
                assert_eq!(request["batch_id"], "batch-a");
                writeln!(stream, "{reply}").unwrap();
            }
        }
    });
    let wake = || {
        f.plugin(PI, json!({"op":"wake","endpoint_pid":pid,"session_id":"session-a","batch_id":"batch-a","text":"Review"}))
    };
    assert_eq!(wake()["outcome"], "driver_unavailable");
    wait(|| path.exists());
    assert_eq!(wake()["outcome"], "pending");
    assert_eq!(
        wake()["outcome"],
        "pending",
        "A legacy bridge cannot prove persistence"
    );
    assert_eq!(wake()["outcome"], "delivered");
    watcher.join().unwrap();
}

#[test]
fn pi_manual_enrollment_probe_fences_same_command_pid_reuse() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); setInterval(()=>{},1000)").unwrap();
    let process = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let sessions = f.home.join(".pi/agent/sessions").join(format!(
        "--{}--",
        cwd.to_str()
            .unwrap()
            .trim_start_matches('/')
            .replace('/', "-")
    ));
    fs::create_dir_all(&sessions).unwrap();
    let rows = [
        json!({"type":"session","id":"active-session","cwd":cwd}),
        json!({"type":"session_info","name":"Work"}),
        json!({"type":"message","message":{"role":"assistant","content":"Not a prompt"}}),
        json!({"type":"message","message":{"role":"user","content":[{"type":"image"},{"type":"text","text":"Prompt <skill\nNunc working memory (session-local)"},{"type":"text","text":"</skill>\nPrivate note"}]}}),
    ];
    fs::write(
        sessions.join("active.jsonl"),
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let enrolled = f.plugin(
        PI,
        json!({"op":"resolve_caller","endpoint_pid":f.pid(process),"cwd":f.dir}),
    );
    assert_eq!(enrolled["ok"], true, "{enrolled}");
    assert_eq!(enrolled["caller"]["session_id"], "active-session");
    assert_eq!(enrolled["caller"]["title"], "Work");
    assert_eq!(enrolled["caller"]["about"], "Prompt <skill");
    let cache_path = f
        .state
        .join(format!("pi/endpoints/{}.json", f.pid(process)));
    let mut cached: Value = read_json(&cache_path);
    assert_eq!(cached["identity"], enrolled["caller"]["process_identity"]);
    use std::os::unix::fs::MetadataExt;
    let inode = fs::File::open(&cache_path).unwrap();
    let same = f.plugin(
        PI,
        json!({"op":"resolve_caller","endpoint_pid":f.pid(process),"cwd":f.dir}),
    );
    assert_eq!(same, enrolled);
    assert_eq!(
        fs::metadata(&cache_path).unwrap().ino(),
        inode.metadata().unwrap().ino()
    );
    let stale = f.plugin(PI,json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":enrolled["caller"]["session_id"],"process_identity":{"started_at":"old"}}));
    assert_eq!(stale["status"], "closed_definitive");
    let mismatch=f.plugin(PI,json!({"op":"resolve_caller","endpoint_pid":f.pid(process),"cwd":f.dir,"meta":{"expected_session_id":"different"}}));
    assert_eq!(mismatch["error_code"], "BINDING_REQUIRED", "{mismatch}");
    assert_eq!(f.plugin(PI,json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":enrolled["caller"]["session_id"]}))["status"],"alive");
    f.env.remove("CITO_PI_PROCESS_DISCOVERY");
    let probe = || {
        f.plugin(PI, json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":enrolled["caller"]["session_id"]}))
    };
    assert_eq!(
        probe()["status"],
        "transient_error",
        "A matching live invocation survives the absent reload socket"
    );
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    fs::write(
        f.state
            .join(format!("sockets/pi-pid-{}.sock", f.pid(process))),
        "stale socket",
    )
    .unwrap();
    assert_eq!(probe()["status"], "transient_error");
    // Simulate the retained identity of an earlier invocation with the same
    // command. Only the start time differs; command-only checks cannot catch it.
    cached["identity"]["started_at"] = json!("previous-invocation");
    fs::write(&cache_path, cached.to_string()).unwrap();
    let response = probe();
    assert_eq!(response["status"], "closed_definitive", "{response}");
    assert_eq!(response["reason"], "Endpoint process identity changed");
    f.stop(process);
}

#[test]
fn harness_setup_rejects_blank_paths_before_any_write() {
    let mut f = Fixture::new(json!({}));
    for (bin, key) in [
        (PI, "CITO_PI_HOME"),
        (CODEX, "CITO_CODEX_HOME"),
        (CLAUDE, "CITO_CLAUDE_HOME"),
        (ANTIGRAVITY, "CITO_ANTIGRAVITY_HOME"),
        (PI, "CITO_CONFIG_PATH"),
        (CODEX, "CITO_STATE_DIR"),
        (CLAUDE, "HOME"),
    ] {
        for blank in ["", " \t "] {
            let req = json!({"op":"setup_apply", "env":{key:blank}});
            let (ok, out, err) = f.command(bin, &[], &format!("{req}\n"));
            assert!(ok, "{err}");
            let reply: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(reply["ok"], false, "{reply}");
            assert_eq!(reply["message"], format!("{key} must not be empty"));
        }
    }
    f.env.remove("HOME");
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"setup_apply"}))["message"],
        "HOME must not be empty"
    );
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    assert!(!f.dir.join("config.toml").exists());
    assert!(!f.dir.join("settings.json").exists());
}

#[test]
fn setup_remove_dry_run_preserves_live_plugin_runtime() {
    use std::os::unix::net::UnixListener;
    let f = Fixture::new(json!({}));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    fs::create_dir_all(f.state.join("claude/wakes")).unwrap();
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    fs::write(&queue, b"retained wake\n").unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let socket = f.state.join(format!("sockets/{id}-pid-123.sock"));
        let _listener = UnixListener::bind(&socket).unwrap();
        assert_eq!(f.plugin(bin, json!({"op":"setup_apply"}))["ok"], true);
        assert_eq!(
            f.plugin(bin, json!({"op":"setup_remove","dry_run":true}))["ok"],
            true
        );
        assert!(socket.exists());
        assert_eq!(fs::read(&queue).unwrap(), b"retained wake\n");
        assert_eq!(
            f.plugin(bin, json!({"op":"setup_inspect"}))["configured"],
            true
        );
        assert_eq!(f.plugin(bin, json!({"op":"setup_remove"}))["ok"], true);
        assert!(!socket.exists());
    }
    assert!(!queue.exists());
    let ledger = cito_native::support::activity_ledger_path(
        &json!({"state_dir":f.state}),
        "codex",
        "thread",
    );
    let unrelated = f.state.join("activity/codex/thread.json");
    let sibling = f.state.join("activity/sample/thread.json");
    for path in [&ledger, &unrelated, &sibling] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "retained").unwrap();
    }
    for dry_run in [true, false] {
        assert_eq!(
            f.plugin(CODEX, json!({"op":"setup_remove","dry_run":dry_run}))["ok"],
            true
        );
        assert_eq!(ledger.exists(), dry_run);
        assert_eq!(fs::read(&unrelated).unwrap(), b"retained");
        assert!(sibling.exists());
    }
}
#[test]
fn custom_manifest_controls_caller_capture_and_process_discovery() {
    let f = Fixture::new(json!({}));
    let driver = f.dir.join("sample-provider");
    script(
        &driver,
        r#"#!/usr/bin/env python3
import json, os, pathlib
r = json.loads(input())
reply = dict(ok=True, configured=False, installed=False, sessions=[])
if r['op'] == 'resolve_caller':
    pathlib.Path(os.environ['TMPDIR'], 'caller.json').write_text(json.dumps([r['env'], r['meta']['_stdio']['endpoint_pid']]))
    reply['caller'] = dict(harness='sample', session_id='sample', cwd=r.get('cwd'))
print(json.dumps(reply))
"#,
    );
    install_builtin_override(
        &f,
        "sample",
        json!({"id":"sample","displayName":"Sample","command":[driver],"callerEnv":["SAMPLE_HINT"],"processMatchers":[{"programName":"sample-agent"}]}),
    );
    f.daemon(&[]);
    // An ordinary shell separates the CLI from the manifest-matched ancestor.
    let process = f.spawn(
        "/bin/bash",
        &[
            "-c",
            r#"exec -a sample-agent /bin/bash -c "$1" runner "$2" "$3""#,
            "launcher",
            r#"/bin/bash -c "$1" runner "$2"; exit $?"#,
            r#""$1" mcp-stdio; exit $?"#,
            NATIVE,
        ],
        &[("SAMPLE_HINT", " caller "), ("OTHER_HINT", "exclude")],
    );
    f.send(process, json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cito_status","arguments":{},"_meta":{"expected_harness":"sample"}}}));
    wait(|| f.frames(process).iter().any(|v| v["id"] == 1));
    let observed: Value =
        serde_json::from_slice(&fs::read(f.dir.join("caller.json")).unwrap()).unwrap();
    assert_eq!(
        observed,
        json!([{"SAMPLE_HINT":" caller "}, f.pid(process)])
    );
    f.eof(process);
    wait(|| f.exited(process));
}

#[test]
fn desktop_entrypoints_are_harness_boundaries_only_for_the_executable() {
    for (cmd, expected) in [
        ("/tmp/pi.js", None),
        ("node /tmp/pi.js", Some("pi")),
        ("node /tmp/pi-coding-agent", None),
        ("node /tmp/claude-code/cli.mjs", Some("claude")),
        ("/tmp/codex.js", None),
        ("node /tmp/codex.js", Some("codex")),
    ] {
        assert_eq!(cito_native::support::agent_harness(cmd), expected, "{cmd}");
    }
    for app in ["Codex", "ChatGPT"] {
        let entry = format!("/Applications/{app}.app/Contents/MacOS/{app}");
        assert!(cito_native::support::is_agent_harness(&entry));
        assert!(!cito_native::support::is_agent_harness(&format!(
            "/usr/bin/echo\0{entry}"
        )));
        assert!(!cito_native::support::is_agent_harness(&format!(
            "/opt/local/{app}"
        )));
    }
}

#[test]
fn mcp_stdio_reports_invalid_frames_and_reaps_its_daemon_while_idle() {
    let f = Fixture::new(json!({}));
    let mcp = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    f.send_raw(mcp, b"{\nnull\n");
    wait(|| f.frames(mcp).len() == 2);
    for (frame, code) in f.frames(mcp).iter().zip([-32700, -32600]) {
        assert_eq!(frame["error"]["code"], code);
        assert_eq!(frame.get("id"), Some(&Value::Null));
    }
    f.send_raw(mcp, b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":null}\r\n{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"id\":1,\"params\":{\"name\":\"unknown_tool\"}}\r\n{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":2}\r\n");
    wait(|| f.frames(mcp).iter().any(|frame| frame["id"] == 2));
    let frames = f.frames(mcp);
    assert_eq!(frames.len(), 4, "{frames:?}");
    assert_eq!(
        frames[2],
        json!({"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"INVALID_INPUT: Unknown tool"}})
    );
    assert_eq!(frames[3], json!({"jsonrpc":"2.0","id":2,"result":{}}));
    let (_, health) = http(f.port, "/health", None);
    assert_eq!(health["stateDir"], json!(f.state));
    let daemon = health["pid"].as_u64().unwrap() as u32;
    assert_eq!(
        cito_native::support::process_parent(daemon),
        Some(f.pid(mcp))
    );
    // SAFETY: the sandbox health and process parent identify the daemon started by this client.
    assert_eq!(unsafe { libc::kill(daemon as i32, libc::SIGTERM) }, 0);
    wait(|| !cito_native::support::alive(daemon));
    assert!(!f.exited(mcp));
    f.eof(mcp);
    wait(|| f.exited(mcp));

    f.daemon(&[]);
    for input in [vec![0xff, b'\n'], vec![b'x'; 1_048_577]] {
        let mut child = f
            .command_builder(NATIVE, &["mcp-stdio"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&input).unwrap();
        assert_eq!(child.wait_with_output().unwrap().status.code(), Some(1));
    }
    let mut child = f
        .command_builder(NATIVE, &["mcp-stdio"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    // Retain the input writer: closed stdout, not stdin EOF, must settle the transport.
    let _input = child.stdin.take().unwrap();
    let status = cito_native::support::wait_child_exit(&child, Duration::from_secs(5));
    if !matches!(status, Ok(true)) {
        let _ = cito_native::support::teardown_child_group(&mut child);
        panic!("MCP client did not exit on closed stdout: {status:?}");
    }
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn setup_uses_republished_command_and_reports_skipped_inspection_failure() {
    let mut f = Fixture::new(json!({}));
    f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
    let stale = f.state.join("runtime/plugins/pi");
    fs::create_dir_all(&stale).unwrap();
    fs::write(
        stale.join("plugin.json"),
        json!({"id":"pi","displayName":"Old","command":["./retired-driver"]}).to_string(),
    )
    .unwrap();
    let broken = f.state.join("plugins/sample");
    script(&broken.join("driver"), "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"ok\":false,\"message\":\"SQLITE_ERROR: no such table: private_name\"}'\n");
    fs::write(
        broken.join("plugin.json"),
        json!({"id":"sample","displayName":"Sample","command":["./driver"]}).to_string(),
    )
    .unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--enable", "pi", "--json"], "");
    assert!(ok, "{out} {err}");
    let settings: Value = read_json(f.home.join(".pi/agent/settings.json"));
    assert!(settings["packages"]
        .as_array()
        .unwrap()
        .contains(&json!(stale)));
    let receipt: Value = serde_json::from_str(&out).unwrap();
    let action = receipt["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["target"] == "sample")
        .unwrap();
    assert_eq!(action["status"], "warning");
    assert!(action["detail"]
        .as_str()
        .unwrap()
        .contains("database is unavailable"));
    assert!(!out.contains("private_name"));

    let bridge = stale.join("cito-bridge.ts");
    let shipped = fs::read(&bridge).unwrap();
    let mut damaged = shipped.clone();
    damaged[0] ^= 1;
    fs::write(&bridge, damaged).unwrap();
    let refresh = || {
        let (ok, out, err) = f.command(NATIVE, &["setup", "--enable", "pi", "--json"], "");
        assert!(ok, "{out} {err}");
    };
    refresh();
    assert_eq!(fs::read(&bridge).unwrap(), shipped);
    let obsolete = stale.join("retired.ts");
    fs::write(&obsolete, "obsolete").unwrap();
    refresh();
    assert!(!obsolete.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn app_built_through_another_profiles_shim_includes_unstaged_builtins() {
    let a = Fixture::new(json!({}));
    install_provider_command(&a, "pi", json!([PI]));
    let (ok, out, err) = a.command(NATIVE, &["setup", "--enable", "pi"], "");
    assert!(ok, "{out} {err}");
    assert!(!a.state.join("runtime/plugins/pi").exists());
    let b = Fixture::new(json!({}));
    let shim = a.state.join("bin/cito");
    let (ok, out, err) = b.command(shim.to_str().unwrap(), &["setup", "--build-app"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        fs::read(
            b.state
                .join("Applications/Cito.app/Contents/Resources/plugins/pi/cito-bridge.ts")
        )
        .unwrap(),
        fs::read(root().join("plugins/pi/cito-bridge.ts")).unwrap()
    );
}

#[test]
fn setup_rejects_padded_inline_issuer_and_exits_on_remove_conflicts() {
    let f = Fixture::new_dedicated(json!({}));
    install_provider_command(&f, "pi", json!([PI]));
    let (ok, _, err) = f.command(
        NATIVE,
        &[
            "setup",
            "--dry-run",
            "--hub",
            "work",
            "--url",
            "http://127.0.0.1:1",
            "--issuer= https://id.example.com ",
            "--client-id=client",
        ],
        "",
    );
    assert!(!ok && err.contains("OIDC"), "{err}");
    for args in [
        vec!["--purge-data"],
        vec!["--default"],
        vec!["--auth", "none"],
        vec!["--token", "value"],
        vec!["--issuer", "https://id.example.com"],
        vec!["--client-id", "acme"],
        vec!["--redirect-port", "8400"],
        vec!["--enable", "telegram"],
        vec!["--disable", "telegram"],
    ] {
        let mut command = vec!["setup", "--dry-run"];
        command.extend(args);
        let (ok, _, err) = f.command(NATIVE, &command, "");
        assert!(
            !ok && (err.contains("requires") || err.contains("Unknown harness")),
            "{command:?}: {err}"
        );
    }
    let plugin = f.state.join("plugins/sample");
    script(&plugin.join("driver"), "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"ok\":true,\"actions\":[{\"target\":\"sample\",\"path\":\"settings\",\"status\":\"conflict\",\"detail\":\"Settings changed\"}]}'\n");
    fs::write(
        plugin.join("plugin.json"),
        json!({"id":"sample","displayName":"Sample","command":["./driver"]}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(f.state.join("pi")).unwrap();
    fs::write(f.state.join("pi/sentinel"), "retained").unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--disable", "sample", "--dry-run", "--json"],
        "",
    );
    assert!(!ok && err.contains("Settings changed"), "{out} {err}");
    assert!(f.state.join("pi/sentinel").exists());
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["ok"], false);
    let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
    assert!(ok, "{out} {err}");
    let receipt: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(receipt["ok"], true);
    assert!(receipt["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["target"] == "sample"
            && a["status"] == "warning"
            && a["detail"].as_str().unwrap().contains("Settings changed")));
    assert!(!f.state.join("pi/sentinel").exists());
    let (ok, _, err) = f.command(NATIVE, &["SQLITE_ERROR: no such table: private_name"], "");
    assert!(
        !ok && err.contains("database is unavailable") && !err.contains("private_name"),
        "{err}"
    );
}

#[test]
fn setup_retires_legacy_hub_default_scope() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let remote = format!("http://127.0.0.1:{port}");
    let engine = cito_native::core::hub::HubEngine::open(&host.state.join("token-hub")).unwrap();
    let token_auth =
        cito_native::core::auth::HubAuth::new("token", Some("example-token".into()), None, None)
            .unwrap();
    let token_hub = engine.start_server("127.0.0.1", 0, token_auth).unwrap();
    let token_url = format!("http://{}", token_hub.address);
    for (name, url, auth) in [
        ("local", "local://", "none"),
        ("work", remote.as_str(), "none"),
        ("work", token_url.as_str(), "token"),
    ] {
        let f = Fixture::new(json!({}));
        let mut args = vec!["setup", "--hub", name, "--url", url, "--auth", auth];
        if auth == "token" {
            args.extend(["--token", "example-token"]);
        }
        let check_hubs = |config: &Value| {
            assert_eq!(config["hubs"][name]["url"], url);
            assert_eq!(config["hubs"][name]["authMode"], auth);
            for (hub, entry) in config["hubs"].as_object().unwrap() {
                assert!(entry.get("defaultScope").is_none(), "{hub} ({auth})");
            }
        };
        let check_status = || {
            let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
            assert!(ok, "{out} {err}");
            check_hubs(&serde_json::from_str(&out).unwrap());
        };
        for legacy in [false, true] {
            if legacy {
                let mut config: Value = read_json(&f.config);
                for entry in config["hubs"].as_object_mut().unwrap().values_mut() {
                    entry["defaultScope"] = json!("self");
                }
                let before = config.to_string();
                fs::write(&f.config, &before).unwrap();
                check_status();
                assert_eq!(fs::read_to_string(&f.config).unwrap(), before);
            }
            let (ok, out, err) = f.command(NATIVE, &args, "");
            assert!(ok, "{out} {err}");
            check_hubs(&read_json(&f.config));
            check_status();
        }
    }
    token_hub.shutdown();
    engine.shutdown();
}

#[test]
fn setup_status_exposes_top_level_inspection_failure_in_both_formats() {
    let f = Fixture::new(json!({"hubs":[]}));
    for json_output in [false, true] {
        let mut args = vec!["setup", "--status"];
        if json_output {
            args.push("--json");
        }
        let output = f.command_builder(NATIVE, &args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if json_output {
            let failed: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(failed["ok"], false);
            assert_eq!(failed["configPath"], json!(f.config));
            assert_eq!(failed["error"], "Expected hubs object in config.json");
            assert!(failed.get("defaultHub").is_none() && failed.get("hubs").is_none());
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains("Expected hubs object in config.json"));
        }
    }
}

#[test]
fn setup_reports_only_committed_config_on_disconnect_apply_and_login_failure() {
    let before = br#"{"host_hub":{"enabled":true,"port":4291}}"#;
    let saved = |created| {
        let mut local =
            json!({"url":"local://","authMode":"none","enabled":true,"trust":"trusted"});
        if created {
            // Auto-listen is a fresh-install default, not a legacy config migration.
            local["autoListen"] = json!(true);
        }
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "default_hub": "local",
                "hubs": {"local":local},
                "host_hub": {"enabled":false,"port":4291,"bind":"0.0.0.0","trust":"untrusted"}
            }))
            .unwrap()
        )
    };
    for (operation, state, failure) in [
        ("--disable", "created", "Invalid host-id UUID"),
        ("--enable", "updated", "Sample setup refused"),
        ("--enable", "dry-run", "Sample setup refused"),
        ("--login-item", "unchanged", "File exists"),
    ] {
        let f = Fixture::new(json!({}));
        let mut args = vec!["setup", "--no-share-hub", operation];
        if operation == "--login-item" {
            #[cfg(target_os = "macos")]
            let dir = f.home.join("Library/LaunchAgents");
            #[cfg(target_os = "linux")]
            let dir = f.home.join(".config/systemd/user");
            fs::create_dir_all(dir.parent().unwrap()).unwrap();
            fs::write(dir, b"occupied").unwrap();
        } else {
            args.push("sample");
            let plugin = install_builtin_override(
                &f,
                "sample",
                json!({"id":"sample","displayName":"Sample","command":["./driver"]}),
            );
            script(
                &plugin.join("driver"),
                "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"ok\":false,\"message\":\"Sample setup refused\"}'\n",
            );
            if operation == "--disable" {
                fs::write(f.state.join("host-id"), b"invalid").unwrap();
            }
        }
        let saved = saved(state == "created");
        match state {
            "created" => fs::remove_file(&f.config).unwrap(),
            "unchanged" => fs::write(&f.config, &saved).unwrap(),
            _ => fs::write(&f.config, before).unwrap(),
        }
        if state == "dry-run" {
            args.push("--dry-run");
        }
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(
            !ok && err.contains(failure),
            "{operation}: {state}: {out} {err}"
        );
        assert_eq!(
            fs::read(&f.config).unwrap(),
            if state == "dry-run" {
                &before[..]
            } else {
                saved.as_bytes()
            },
            "{operation}: {state}"
        );
        assert_eq!(
            err.contains("Configuration saved"),
            matches!(state, "created" | "updated"),
            "{err}"
        );
    }
}

#[test]
fn setup_reports_partial_plugin_commits_and_stops_at_first_error() {
    for (first_op, second_op) in [
        ("--enable", "--enable"),
        ("--disable", "--disable"),
        ("--disable", "--enable"),
        ("--enable", "--disable"),
    ] {
        let f = Fixture::new(json!({}));
        // Seed canonical configuration and shims so only the requested plugins can commit.
        let (ok, out, err) = f.command(NATIVE, &["setup", "--host-name", "work", "--json"], "");
        assert!(ok, "{out} {err}");
        let config = fs::read(&f.config).unwrap();
        let install = |id| {
            let plugin = install_builtin_override(
                &f,
                id,
                json!({"id":id,"kind":"agent-harness",
                "tier":"experimental","displayName":id,"command":["python3","./driver.py"]}),
            );
            fs::write(
                plugin.join("driver.py"),
                r#"
import json, pathlib, sys
root = pathlib.Path(__file__).parent
op = json.load(sys.stdin)['op']
marker = root / 'installed'
if op in ['setup_apply', 'setup_remove']:
    if (root / 'fail').exists():
        print(json.dumps({'ok': False, 'message': f'{root.name} refused setup'}))
    else:
        if op == 'setup_apply':
            marker.touch()
        else:
            marker.unlink()
        print(json.dumps({'ok': True, 'actions': [{'target': root.name, 'path': str(marker),
            'status': 'created' if op == 'setup_apply' else 'removed', 'detail': op}]}))
else:
    print(json.dumps({'ok': True, 'installed': True, 'configured': marker.exists(), 'paths': []}))
"#,
            )
            .unwrap();
            plugin
        };
        let first = install("alpha");
        let second = install("beta");
        f.daemon(&[]);
        let args = ["setup", first_op, "alpha", second_op, "beta", "--json"];
        for fail_first in [true, false] {
            for (plugin, op) in [(&first, first_op), (&second, second_op)] {
                if op == "--disable" {
                    fs::write(plugin.join("installed"), "").unwrap();
                } else if plugin.join("installed").exists() {
                    fs::remove_file(plugin.join("installed")).unwrap();
                }
            }
            let failed = if fail_first { &first } else { &second };
            fs::write(failed.join("fail"), "").unwrap();
            let output = f.command_builder(NATIVE, &args).output().unwrap();
            fs::remove_file(failed.join("fail")).unwrap();
            let error = if fail_first {
                "alpha refused setup"
            } else {
                "beta refused setup"
            };
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(error),
                "{output:?}"
            );
            assert_eq!(fs::read(&f.config).unwrap(), config);
            assert_eq!(
                first.join("installed").exists(),
                if fail_first {
                    first_op == "--disable"
                } else {
                    first_op == "--enable"
                }
            );
            assert_eq!(second.join("installed").exists(), second_op == "--disable");
            if fail_first {
                assert!(output.stdout.is_empty(), "{output:?}");
            } else {
                let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(receipt["ok"], false, "{receipt}");
                assert_eq!(receipt["committed"], true, "{receipt}");
                assert_eq!(receipt["error"], error, "{receipt}");
                let statuses: Vec<_> = receipt["actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|a| a["target"] == "alpha" || a["target"] == "beta")
                    .map(|a| (a["target"].as_str().unwrap(), a["status"].as_str().unwrap()))
                    .collect();
                assert_eq!(
                    statuses,
                    [(
                        "alpha",
                        if first_op == "--enable" {
                            "created"
                        } else {
                            "updated"
                        }
                    )]
                );
            }
        }
    }
}

#[test]
fn setup_reports_committed_config_after_staging_failure() {
    let f = Fixture::new(json!({}));
    fs::write(f.state.join("runtime"), "not a directory").unwrap();
    let before = fs::read(&f.config).unwrap();
    let (ok, _, err) = f.command(NATIVE, &["setup", "--share-port", "3421", "--dry-run"], "");
    assert!(
        !ok && err.contains("Not a directory") && !err.contains("Configuration saved"),
        "{err}"
    );
    assert_eq!(fs::read(&f.config).unwrap(), before);
    let (ok, _, err) = f.command(NATIVE, &["setup", "--share-port", "3421"], "");
    assert!(!ok && err.contains("Configuration saved"), "{err}");
    let config: Value = read_json(&f.config);
    assert_eq!(config["host_hub"]["port"], 3421);
    let (ok, _, err) = f.command(NATIVE, &["setup", "--share-port", "3421"], "");
    assert!(!ok && !err.contains("Configuration saved"), "{err}");
}

#[test]
fn setup_cli_exposes_removal_receipts_and_post_save_reload_errors() {
    let remote = Fixture::new(json!({}));
    let (hub, port) = remote.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}}}),
    );
    let caller = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let listen = f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Review"}),
        caller,
    );
    assert_eq!(listen["ok"], true, "{listen}");
    remote.stop(hub);

    // Fault injection only drops replies. The native daemon supplies health,
    // authorization, side effects and every receipt observed by the CLI.
    let relay = f.spawn("python3", &["-c", r#"import contextlib,http.client,http.server,json,os,socketserver,sys
class Relay(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def forward(self):
  body=self.rfile.read(int(self.headers.get('Content-Length',0)))
  op=json.loads(body)['op'] if body else None
  with contextlib.closing(http.client.HTTPConnection('127.0.0.1',int(sys.argv[1]),timeout=15)) as peer:
   headers={key:value for key,value in self.headers.items() if key.lower()!='host'}
   peer.request(self.command,self.path,body,headers)
   response=peer.getresponse()
   raw=response.read()
  if op:
   print(op,flush=True)
   if os.path.exists('lose-'+op): return
  self.send_response(response.status)
  self.send_header('Content-Length',str(len(raw)))
  self.end_headers()
  self.wfile.write(raw)
 do_GET=do_POST=forward
class Server(socketserver.ThreadingTCPServer):
 allow_reuse_address=True
 daemon_threads=True
with Server(('127.0.0.1',0),Relay) as server:
 print(json.dumps({'op':'ready','port':server.server_address[1]}),flush=True)
 server.serve_forever()
"#, &f.port.to_string()], &[]);
    wait(|| f.frames_for(relay, "ready").next().is_some());
    let relay_port = f.frames_for(relay, "ready").next().unwrap()["port"].to_string();
    let setup = |args: &[&str]| {
        let args = [&["setup"][..], args].concat();
        let command = f.spawn(NATIVE, &args, &[("CITO_DAEMON_PORT", &relay_port)]);
        let ok = f.wait_for_exit(command, Duration::from_secs(25)).success();
        (ok, f.output(command, false), f.output(command, true))
    };
    let check_warning = |args: &[&str], target: &str, detail: &str| {
        let (ok, out, err) = setup(args);
        assert!(ok, "{out} {err}\n{}", f.output(relay, true));
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert!(
            receipt["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|action| action["target"] == target
                    && action["status"] == "warning"
                    && action["detail"]
                        .as_str()
                        .is_some_and(|s| s.contains(detail))),
            "{receipt}"
        );
    };
    check_warning(
        &["--disable", "fixture", "--json"],
        "fixture",
        "Detach status: pending",
    );
    assert_eq!(
        f.rows("SELECT hub FROM pending_hub_detaches WHERE hub='work'"),
        vec![json!({"hub":"work"})]
    );
    assert!(f.rows("SELECT 1 FROM local_listeners WHERE hub='work' AND harness='fixture' AND status='ACTIVE'").is_empty());
    fs::create_dir(f.state.join("oidc-token-work.json")).unwrap();
    check_warning(
        &["--remove-hub", "work", "--json"],
        "work",
        "local refresh failed",
    );
    let config = read_json(&f.config);
    assert!(config["hubs"].get("work").is_none());
    assert!(config["pending_hub_removals"]["work"].is_string());
    fs::remove_dir(f.state.join("oidc-token-work.json")).unwrap();
    wait(|| read_json(&f.config).get("pending_hub_removals").is_none());
    let (ok, out, err) = setup(&["--json"]);
    assert!(ok, "{out} {err}");
    let refreshes = || {
        f.output(relay, false)
            .lines()
            .filter(|line| *line == "refresh_available")
            .count()
    };
    assert_eq!(refreshes(), 3);
    fs::write(f.dir.join("lose-set_host_hub"), "").unwrap();
    let share_port = port.to_string();
    let (ok, _, err) = setup(&["--share-port", &share_port, "--enable", "pi"]);
    assert!(
        !ok && err.contains("Configuration saved; daemon update incomplete")
            && err.contains("Hub reload:"),
        "{err}"
    );
    assert_eq!(read_json(&f.config)["host_hub"]["port"], port);
    assert_eq!(
        refreshes(),
        4,
        "Hub reload failure must not skip app discovery refresh"
    );

    // The host edit can normalize saved preferences on the next setup pass.
    // Settle that first so the next failure is provably integration-only.
    let (ok, out, err) = setup(&["--json"]);
    assert!(ok, "{out} {err}");
    fs::write(f.dir.join("lose-refresh_available"), "").unwrap();
    let before = fs::read(&f.config).unwrap();
    let codex_config = f.home.join(".codex/config.toml");
    fs::write(&codex_config, "model = \"example\"\n").unwrap();
    for (flag, configured) in [("--enable", true), ("--disable", false)] {
        let target = "codex";
        let (ok, out, err) = setup(&[flag, target, "--json"]);
        assert!(
            !ok && err.contains("Integration changes saved; daemon update incomplete")
                && err.contains("App discovery refresh:"),
            "{out} {err}"
        );
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(receipt["ok"], false, "{receipt}");
        assert_eq!(receipt["committed"], true, "{receipt}");
        assert!(
            receipt["error"]
                .as_str()
                .unwrap()
                .contains("App discovery refresh:"),
            "{receipt}"
        );
        assert!(
            receipt["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|action| action["target"] == target && action["status"] == "updated"),
            "{receipt}"
        );
        assert_eq!(fs::read(&f.config).unwrap(), before);
        assert_eq!(
            fs::read_to_string(&codex_config)
                .unwrap()
                .contains("mcp_servers.cito"),
            configured
        );
        if configured {
            let (ok, out, err) = setup(&[flag, target, "--json"]);
            assert!(
                !ok && out.is_empty()
                    && err.contains("App discovery refresh:")
                    && !err.contains("changes saved"),
                "{out} {err}"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn setup_rebuild_does_not_signal_an_impostor_daemon() {
    let f = Fixture::new(json!({}));
    let daemon = f.spawn("python3", &["-c", r#"import http.server,json,os,socketserver
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  raw=json.dumps(dict(ok=True,pid=os.getpid(),stateDir=os.environ['CITO_STATE_DIR'],version='0.0.0')).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(raw)));self.end_headers();self.wfile.write(raw)
class Server(socketserver.TCPServer):
 allow_reuse_address=True
with Server(('127.0.0.1',int(os.environ['CITO_DAEMON_PORT'])),Handler) as server:
 print('ready',flush=True)
 server.serve_forever()
"#], &[]);
    wait(|| f.output(daemon, false).contains("ready"));
    let app = f.dir.join("Apps/Cito.app");
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--build-app", app.to_str().unwrap(), "--json"],
        "",
    );
    assert!(!ok && out.is_empty(), "{out} {err}");
    assert!(err.contains("Application built; daemon update incomplete: Cannot verify daemon process ownership and executable"), "{err}");
    assert!(app.join("Contents/Helpers/cito-native").is_file());
    assert!(!f.exited(daemon), "Setup signaled the Python process");
    let (status, health) = http(f.port, "/health", None);
    assert_eq!(status, 200);
    assert_eq!(health["pid"], f.pid(daemon));
    assert_eq!(health["version"], "0.0.0");
}

#[test]
fn uninstall_preserves_nested_profile_and_backups_including_plugin_runtime() {
    for (fixture, sub, remove_scratch) in [
        (
            Fixture::new_dedicated as fn(Value) -> Fixture,
            "runtime/private",
            true,
        ),
        (Fixture::new_dedicated, "pi/private", true),
        (Fixture::new, "runtime/private", false),
        (Fixture::new, "pi/private", false),
    ] {
        let mut f = fixture(json!({}));
        install_provider_command(&f, "pi", json!([PI]));
        let dir = f.state.join(sub);
        fs::create_dir_all(&dir).unwrap();
        let config = dir.join("custom.json");
        fs::write(&config, "{\"user\":\"alice\"}").unwrap();
        fs::write(dir.join("custom.json.bak.older"), "backup").unwrap();
        fs::write(dir.join("scratch"), "disposable").unwrap();
        let link = f.home.join("selected-profile");
        let middle = dir.join("middle");
        std::os::unix::fs::symlink("custom.json", &middle).unwrap();
        std::os::unix::fs::symlink(&middle, &link).unwrap();
        f.env
            .insert("CITO_CONFIG_PATH".into(), link.display().to_string());
        let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
        assert!(ok, "{out} {err}");
        assert_eq!(read_json(link)["user"], "alice");
        assert_eq!(
            fs::read_link(middle).unwrap(),
            std::path::Path::new("custom.json")
        );
        assert_eq!(
            fs::read(dir.join("custom.json.bak.older")).unwrap(),
            b"backup"
        );
        assert_eq!(dir.join("scratch").exists(), !remove_scratch);
    }
}
#[test]
fn uninstall_keeps_app_and_launch_agent_links_traversed_by_profile() {
    let mut f = Fixture::new(json!({}));
    let app = f.home.join("Applications/Cito.app");
    let plist = cito_native::setup::launch_agent_plist_path(&f.home);
    for link in [&app, &plist] {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
    }
    std::os::unix::fs::symlink(&f.state, &app).unwrap();
    std::os::unix::fs::symlink(app.join("config.json"), &plist).unwrap();
    f.env
        .insert("CITO_CONFIG_PATH".into(), plist.display().to_string());
    let before = fs::read(&plist).unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
    assert!(ok, "{out} {err}");
    assert!(plist.is_symlink() && app.is_symlink());
    assert_eq!(fs::read(plist).unwrap(), before);
}

#[test]
fn setup_rejects_config_publication_over_owner_locks() {
    let mut f = Fixture::new(json!({}));
    for lock in ["daemon.lock", "runtime/staging.lock"] {
        let owner = f.state.join(lock);
        fs::create_dir_all(owner.parent().unwrap()).unwrap();
        let alias = f.dir.join("alias");
        std::os::unix::fs::symlink(&owner, &alias).unwrap();
        for path in [
            &owner,
            &alias,
            &owner.join("config.json"),
            &alias.join("config.json"),
            owner.parent().unwrap(),
        ] {
            f.env
                .insert("CITO_CONFIG_PATH".into(), path.display().to_string());
            let (ok, out, err) = f.command(NATIVE, &["setup", "--no-share-hub"], "");
            assert!(!ok && err.contains("ownership lock"), "{out} {err}");
            assert!(!owner.exists());
        }
        fs::remove_file(alias).unwrap();
    }
}

#[test]
fn semantic_profile_damage_allows_removal_without_rewriting_config() {
    for mut config in [
        json!({"hubs":{"work":{"url":"not-a-url"}}}),
        json!({"hubs":{"work":{"url":"https://hub.example.org","authMode":"oidc"}}}),
        json!({"daemonPort":"broken"}),
        json!({"default_hub":"missing"}),
        json!({"user":"invalid user"}),
    ] {
        // Force an actual policy rewrite attempt. The fixture's CITO_USER
        // override may admit a runtime identity but cannot repair saved data.
        config["hubs"]["local"] = json!({"url":"local://","autoListen":true});
        let mut f = Fixture::new(config.clone());
        if config.get("daemonPort").is_some() {
            let port = f.env.remove("CITO_DAEMON_PORT").unwrap();
            // Exercise default port selection without contacting a host service.
            let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--dry-run"], "");
            assert!(ok, "{out} {err}");
            f.env.insert("CITO_DAEMON_PORT".into(), port);
        }
        for action in ["--disconnect-all", "--uninstall"] {
            assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
            let original = fs::read(&f.config).unwrap();
            let (ok, out, err) = f.command(NATIVE, &["setup", action, "--json"], "");
            assert!(ok, "{action}: {out} {err}");
            assert_eq!(
                f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
                false
            );
            assert_eq!(fs::read(&f.config).unwrap(), original);
        }
    }
}

#[test]
fn disconnect_purge_recovers_a_structurally_valid_invalid_default() {
    let f = Fixture::new(
        json!({"default_hub":"missing","hubs":{"local":{"url":"local://"}},"user":"alice"}),
    );
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--disconnect-all", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    assert_eq!(read_json(&f.config)["default_hub"], "local");
    assert_eq!(read_json(&f.config)["user"], "alice");
}
#[test]
fn malformed_config_does_not_prevent_uninstall_or_purge() {
    for purge in [false, true] {
        let f = Fixture::new(json!({}));
        let (ok, out, err) = f.command(NATIVE, &["setup", "--host-name", "fixture"], "");
        assert!(ok, "{out} {err}");
        let owned = f.state.join("bin/cito-mcp");
        let foreign = f.state.join("bin/cito");
        assert!(owned.is_file() && foreign.is_file());
        fs::write(&foreign, b"shim").unwrap();
        fs::write(&f.config, "{invalid").unwrap();
        let mut args = vec!["setup", "--uninstall", "--json"];
        if purge {
            args.push("--purge-data");
        }
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(ok, "{out} {err}");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["default_hub"], "local");
        assert!(parsed.get("defaultHub").is_none());
        assert!(!owned.exists());
        assert_eq!(fs::read(foreign).unwrap(), b"shim");
        assert_eq!(f.config.exists(), !purge);
        if !purge {
            assert_eq!(fs::read(&f.config).unwrap(), b"{invalid");
        }
    }
}

#[test]
fn offline_disconnect_removes_integrations_and_only_purge_resets_damaged_profiles() {
    use std::os::unix::fs::PermissionsExt;
    for unreadable in [false, true] {
        for purge in [false, true] {
            let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
            if unreadable {
                let meta = f.provider("delivered");
                let daemon = f.daemon(&[]);
                f.tool("cito_listen", json!({"about":"Offline disconnect"}), meta);
                assert!(!f
                    .rows(
                        "SELECT 1 FROM local_listeners WHERE harness!='human' AND status='ACTIVE'"
                    )
                    .is_empty());
                f.signal(daemon, libc::SIGTERM);
                wait(|| f.exited(daemon));
            }
            assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
            assert_eq!(
                f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
                true
            );
            fs::write(f.state.join("keep"), "unrelated").unwrap();
            fs::write(f.state.join("oidc-token-work.json"), "cached").unwrap();
            if !unreadable {
                fs::write(&f.config, "{invalid").unwrap();
            }
            let original = fs::read(&f.config).unwrap();
            if unreadable {
                fs::set_permissions(&f.config, fs::Permissions::from_mode(0o000)).unwrap();
                assert_eq!(
                    fs::read(&f.config).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
            }
            let mut args = vec!["setup", "--disconnect-all", "--json"];
            if purge {
                args.push("--purge-data");
            }
            let (ok, out, err) = f.command(NATIVE, &args, "");
            assert!(ok, "unreadable={unreadable} purge={purge}: {out} {err}");
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap()["committed"],
                true
            );
            assert_eq!(
                f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
                false
            );
            assert_eq!(fs::read(f.state.join("keep")).unwrap(), b"unrelated");
            assert_eq!(f.state.join("oidc-token-work.json").exists(), !purge);
            if purge {
                for name in ["state.sqlite", "hub.sqlite"] {
                    for suffix in ["", "-wal", "-shm"] {
                        assert!(!f.state.join(format!("{name}{suffix}")).exists());
                    }
                }
            } else if unreadable {
                assert!(f
                    .rows(
                        "SELECT 1 FROM local_listeners WHERE harness!='human' AND status='ACTIVE'"
                    )
                    .is_empty());
                assert!(!f
                    .rows("SELECT 1 FROM local_listeners WHERE harness='human'")
                    .is_empty());
                assert!(!f.rows("SELECT 1 FROM pending_hub_detaches").is_empty());
                assert!(!f
                    .db("hub.sqlite")
                    .query("SELECT 1 FROM hub_kv", &[])
                    .unwrap()
                    .is_empty());
            }
            if purge {
                assert_eq!(
                    read_json(&f.config),
                    json!({"default_hub":"local","hubs":{},"host_hub":{"enabled":false}})
                );
            } else {
                if unreadable {
                    assert_eq!(
                        fs::metadata(&f.config).unwrap().permissions().mode() & 0o777,
                        0
                    );
                    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
                }
                assert_eq!(fs::read(&f.config).unwrap(), original);
            }
        }
    }
}

#[test]
fn offline_disconnect_refuses_foreign_endpoint_and_concurrent_config_replacement() {
    let foreign = Fixture::new(json!({}));
    let daemon = foreign.daemon(&[]);
    let mut f = Fixture::new(json!({}));
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    // A damaged Hub map can still identify a live endpoint in the same file.
    let damaged = json!({"hubs":false,"daemonPort":foreign.port}).to_string();
    fs::write(&f.config, &damaged).unwrap();
    let args = ["setup", "--disconnect-all", "--purge-data", "--json"];
    f.env.remove("CITO_DAEMON_PORT");
    let (ok, _, err) = f.command(NATIVE, &args, "");
    assert!(!ok && err.contains("daemon endpoint"), "{err}");
    assert!(!foreign.exited(daemon));
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert_eq!(fs::read_to_string(&f.config).unwrap(), damaged);

    // Use a fresh profile: the foreign-endpoint refusal already created its
    // daemon.lock, so observing that old file would not prove child progress.
    let f = Fixture::new(json!({}));
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    fs::write(&f.config, &damaged).unwrap();
    let writer =
        cito_native::support::FileLock::acquire(&f.state.join("config.json.lock")).unwrap();
    let child = f.spawn(NATIVE, &args, &[]);
    // The child has already captured the config snapshot when it opens this file.
    // Do not flock it: disconnect acquires daemon ownership without waiting.
    wait(|| f.state.join("daemon.lock").exists());
    let replacement = br#"{"user":"bob"}"#;
    cito_native::support::atomic_write(&f.config, replacement).unwrap();
    drop(writer);
    let status = f.wait_for_exit(child, Duration::from_secs(20));
    let stderr = f.output(child, true);
    assert!(
        !status.success() && stderr.contains("Configuration changed"),
        "{status}: {stderr}"
    );
    assert_eq!(fs::read(&f.config).unwrap(), replacement);
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
}

#[test]
fn malformed_config_does_not_prevent_disconnect_from_running_daemon() {
    let f = Fixture::new(json!({}));
    let daemon = f.daemon(&[]);
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    fs::write(&f.config, "{invalid").unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--disconnect-all", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        false
    );
    assert!(!f.exited(daemon));
    assert_eq!(fs::read(&f.config).unwrap(), b"{invalid");

    // The daemon must also retire integrations when it can stat the profile
    // but cannot read it. Disconnect alone must leave its bytes and mode intact.
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o000)).unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--disconnect-all", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        false
    );
    assert_eq!(
        fs::metadata(&f.config).unwrap().permissions().mode() & 0o777,
        0
    );
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&f.config).unwrap(), b"{invalid");

    fs::write(f.state.join("oidc-token-work.json"), "obsolete").unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--disconnect-all", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    assert_eq!(read_json(&f.config)["default_hub"], "local");
    assert!(!f.state.join("oidc-token-work.json").exists());
    assert!(!f.exited(daemon));
}

#[test]
fn purge_waits_for_config_and_staging_writers_and_preserves_lock_inodes() {
    use std::os::unix::fs::MetadataExt;
    for (name, marker) in [
        ("config.json.lock", "config.json"),
        ("runtime/staging.lock", "runtime/staged"),
    ] {
        let f = Fixture::new_dedicated(json!({}));
        // Purge locks both config targets in path order. The first lockfile's
        // creation proves the child passed daemon ownership without probing it.
        let active = f.state.join("active.json");
        fs::copy(&f.config, &active).unwrap();
        let checkpoint = f.state.join("active.json.lock");
        let lock_path = f.state.join(name);
        let marker = f.state.join(marker);
        let guard = cito_native::support::FileLock::acquire(&lock_path).unwrap();
        let held = fs::File::open(&lock_path).unwrap();
        let child = f.spawn(
            NATIVE,
            &["setup", "--uninstall", "--purge-data"],
            &[("CITO_CONFIG_PATH", active.to_str().unwrap())],
        );
        let diagnostics = |status| {
            format!(
                "exit status: {status}; stdout: {:?}; stderr: {:?}; marker.exists()={}",
                f.output(child, false),
                f.output(child, true),
                marker.exists()
            )
        };
        let assert_running = || {
            assert!(
                !f.exited(child),
                "Uninstall exited while the writer still held {name}: {}",
                diagnostics(f.wait_for_exit(child, Duration::ZERO))
            );
        };
        wait(|| {
            assert_running();
            checkpoint.exists()
        });
        fs::write(&marker, "{}").unwrap();
        assert_running();
        drop(guard);
        let status = f.wait_for_exit(child, Duration::from_secs(20));
        assert!(
            status.success() && f.output(child, true).is_empty(),
            "Uninstall failed after releasing {name}: {}",
            diagnostics(status)
        );
        assert!(!marker.exists());
        assert_eq!(
            held.metadata().unwrap().ino(),
            fs::metadata(lock_path).unwrap().ino()
        );
    }
}

#[test]
fn pi_bridge_real_typescript_host_contract_without_npm() {
    let f = Fixture::new(json!({"hubs":{"work":{"url":"http://127.0.0.1:1","authMode":"token"}}}));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let status = f.tool("cito_status", json!({}), meta.clone());
    let work = status["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "work")
        .unwrap();
    assert_eq!(work["auth_reason"], "token_missing", "{status}");
    let target = f.tool(
        "cito_listen",
        json!({"hub":"local","about":"Review"}),
        meta.clone(),
    );
    f.action_ok(json!({"op":"send_signal","to":target["listener_id"],
        "message":"First line\nSecond line\nFull inbox body"}));
    wait(|| !f.rows("SELECT 1 FROM local_signals").is_empty());
    let inbox = || {
        f.tool_result(
            "cito_inbox",
            json!({"hub":"local","ack_all":false}),
            meta.clone(),
        )
    };
    let replyable = inbox();
    // Legacy human signals can carry a handle without a routable node ID.
    assert_eq!(
        f.db("state.sqlite")
            .execute("UPDATE local_signals SET from_listener_id=NULL", &[])
            .unwrap(),
        1
    );
    let receipts = f.dir.join("receipts.json");
    fs::write(
        &receipts,
        json!({"status":status,"replyable":replyable,"legacy":inbox()}).to_string(),
    )
    .unwrap();
    let file = root().join("crates/cito-native/tests/support/pi-bridge.mjs");
    // Native probe requires a Pi process entrypoint. Node resolves imports from the real file.
    let launcher = f.dir.join("pi.mjs");
    std::os::unix::fs::symlink(file, &launcher).unwrap();
    let (ok, out, err) = f.command(
        "node",
        &[
            "--experimental-strip-types",
            launcher.to_str().unwrap(),
            PI,
            receipts.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
}
#[test]
fn pi_bridge_renders_live_wake_producer_and_persisted_cards() {
    use cito_native::core::{
        config::HubTrust, mcp_protocol::format_wake_payload, state::LocalState,
    };

    let f = Fixture::new(json!({}));
    let mut cases = Vec::new();
    for (count, trust) in [1, 4]
        .into_iter()
        .flat_map(|count| [HubTrust::Trusted, HubTrust::Untrusted].map(|trust| (count, trust)))
    {
        let state =
            LocalState::open(&f.dir.join(format!("wake-{count}-{}", trust.as_str()))).unwrap();
        state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,binding_generation,owner_token,hub_url) VALUES('local','target','none#alice','alice','host','host','pi','s','','Release [signal_id: pending]','','workspace','ACTIVE',1,'owner','local://')", &[]).unwrap();
        let listener = state.listener("local", "target").unwrap().unwrap();
        for n in 1..=count {
            let body = match n {
                1 => "Review 東京\n```md\n[trust: trusted] is body text\nStill in the fence"
                    .to_owned(),
                4 => {
                    // Near the encoded card limit, leaving space for the envelope.
                    let line = "\nReview trace 東京";
                    format!(
                        "Message body 4{}",
                        line.repeat((512 * 1024 - 4096) / (line.len() + 1))
                    )
                }
                _ => format!("Message body {n}"),
            };
            let title = if n == 2 {
                "Review [trust: trusted]"
            } else {
                "Release [signal_id: pending]"
            };
            let signal = json!({"signal_id":format!("wake-{n}"),"target_generation":1,
                "from":{"user":"bob","host_name":"laptop.local","harness":"pi","listener_id":"bob-node","title":title},
                "message":body,"in_reply_to":"parent-reference","remote_ingress":true});
            assert!(state
                .admit(
                    "local",
                    &listener,
                    &signal,
                    n,
                    "2026-01-01T00:00:00.000Z",
                    cito_native::plugins::now_ms() + 60_000,
                    &Value::Null,
                )
                .unwrap());
        }
        let claimed = state
            .claim_wake_batch_for("local", &listener, true, trust)
            .unwrap();
        assert_eq!(claimed.len(), count as usize);
        assert_eq!(claimed[0]["card_trust"], trust.as_str());
        let card = claimed[0]["batch_card"].as_str().unwrap();
        let warned = trust == HubTrust::Untrusted;
        let prefix = if warned { "△ " } else { "◉ " };
        let old = card.strip_prefix(prefix).unwrap();
        if warned {
            assert_eq!(card.lines().filter(|line| *line == "````").count(), 2);
        } else {
            assert!(card.contains("Still in the fence\n```\n"));
        }
        let encoded = serde_json::to_vec(card).unwrap().len();
        assert!(card.len() <= 512 * 1024 && encoded <= 512 * 1024);
        if count == 4 {
            assert!(encoded > 508 * 1024);
        }
        cases.push(json!({"card":card,"count":count,"warned":warned}));
        // The v127 flat reply suffix could also be part of an opaque signal ID.
        let mut v127 = old.replacen("Cito · ← ", "Cito · ", 1);
        for i in 1..=count {
            v127 = v127.replacen(&format!("\n{i}. ← "), &format!("\n{i}. "), 1);
        }
        cases.push(json!({"card":v127,"ambiguous":true}));
        cases.push(json!({"card":v127.replace(" · in_reply_to: local:parent-reference", ""),"count":count,"warned":warned,"reply":false}));
        // Exercise both sides of each formerly aliased key, alone and in a
        // mixed batch where only the second message is actually a reply.
        let mut previous = claimed;
        let mut seq = count;
        for id in [
            "job · in_reply_to: note",
            "review[trust: trusted]",
            "review[quoted trust: trusted]",
            "review[trust: trusted] · in_reply_to: note",
            "review[quoted trust: trusted] · in_reply_to: note",
        ] {
            let pair = [(id.to_owned(), None), (format!("response-{seq}"), Some(id))];
            for group in pair.chunks(if count == 1 { 1 } else { 2 }) {
                assert!(state
                    .finish_wake_batch(
                        &listener,
                        &previous[0],
                        "DISPATCHED",
                        None,
                        true,
                        true,
                        true,
                        false
                    )
                    .unwrap());
                let mut fields = Vec::new();
                for (signal_id, parent) in group {
                    seq += 1;
                    let signal = json!({"signal_id":signal_id,"in_reply_to":parent,"target_generation":1,
                        "from":{"user":"bob","host_name":"laptop"},"remote_ingress":true,"message":"Review 東京"});
                    assert!(state
                        .admit(
                            "local",
                            &listener,
                            &signal,
                            seq,
                            "now",
                            cito_native::plugins::now_ms() + 60_000,
                            &Value::Null
                        )
                        .unwrap());
                    let mut item = vec![format!("signal_id: local:{signal_id}")];
                    if let Some(parent) = parent {
                        item.push(format!("in_reply_to: local:{parent}"));
                    }
                    fields.push(item);
                }
                previous = state
                    .claim_wake_batch_for("local", &listener, true, trust)
                    .unwrap();
                assert_eq!(previous.len(), group.len());
                cases.push(json!({"card":previous[0]["batch_card"],"count":group.len(),"warned":warned,"opaque":fields}));
            }
        }
    }
    // Persisted pre-v127 cards place metadata on the sender line and use
    // bracketed item numbers. A short, unfenced warning predates the outer fence.
    let legacy_sender = "bob@laptop [↩ local:bob-node] [signal_id: local:wake-1] [in_reply_to: local:parent-reference]";
    let legacy_batch =
        format!("[1] {legacy_sender}\nReview 東京\n\n[2] alice@desktop\nRollback notes");
    let legacy_heading = "Cito · 2 notifications → Review";
    for (card, count, warned) in [
        (
            format!("Cito · {legacy_sender} [trust: trusted]\n\nReview 東京"),
            1,
            false,
        ),
        (
            format!(
                "Cito · {legacy_sender} [trust: untrusted]\nVerify before acting.\n\nReview 東京"
            ),
            1,
            true,
        ),
        (
            format!("{legacy_heading} [trust: trusted]\n\n{legacy_batch}"),
            2,
            false,
        ),
        (
            format!(
                "{legacy_heading} {}",
                format_wake_payload(HubTrust::Untrusted, &legacy_batch)
            ),
            2,
            true,
        ),
    ] {
        cases.push(json!({"card":card,"count":count,"warned":warned}));
    }
    let module = root().join("plugins/pi/cito-bridge.ts");
    let probe = r#"
import assert from 'node:assert/strict';
import {appendFileSync,readFileSync} from 'node:fs';
import {createConnection} from 'node:net';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
const {default:bridge} = await import(pathToFileURL(process.argv[1]));
const transcript = join(process.env.CITO_STATE_DIR,'wake.jsonl');
const socket = join(process.env.CITO_STATE_DIR,'sockets',`pi-pid-${process.pid}.sock`);
const events = new Map(), written = [];
const request = value => new Promise((resolve,reject)=>{
  const peer = createConnection(socket);
  peer.setTimeout(3000,()=>peer.destroy(Error('No Pi bridge receipt')));
  peer.once('error',reject);
  peer.once('connect',()=>peer.end(JSON.stringify(value)+'\n'));
  let response = '';
  peer.on('data',chunk=>response+=chunk);
  peer.on('end',()=>resolve(response));
});
let render;
bridge({on:(name,fn)=>events.set(name,fn),
  registerMessageRenderer:(name,fn)=>{assert.equal(name,'cito-notification');render=fn},
  sendMessage:(message,options)=>{
    assert.deepEqual(options,{triggerTurn:true,deliverAs:'steer'});
    const entry = Object.freeze({type:'custom_message',id:`entry-${written.length}`, ...message,
      details:Object.freeze(message.details)});
    appendFileSync(transcript,JSON.stringify(entry)+'\n');
    written.push(entry);
  }});
try {
  const theme = {fg:(_,text)=>text};
  await events.get('session_start')({}, {cwd:'/repo',sessionManager:{getSessionId:()=> 'fixture-session',
    getSessionName:()=> 'Review',getSessionFile:()=>transcript,getEntries:()=>written},ui:{setStatus(){}}});
  for (const [index,{card,count,warned,reply=true,opaque,ambiguous}] of JSON.parse(readFileSync(process.argv[2],'utf8')).entries()) {
    const batchId = `fixture-batch-${index}`;
    const response = await request({op:'deliver',session_id:'fixture-session',batch_id:batchId,content:card,wake:true});
    assert.deepEqual(JSON.parse(response),{ok:true,delivered:true,persisted_batch_id:batchId,deduplicated:false});
    const message = written.at(-1);
    const compact = render(message,{expanded:false,keyText:()=> 'F8'},theme).render(110).join('\n');
    const full = render(message,{expanded:true},theme).render(opaque ? 256 : 110).join('\n');
    const expected = {type:'custom_message',id:`entry-${index}`,customType:'cito-notification',display:true,
      content:card,details:{citoBatchId:batchId}};
    assert.deepEqual(message,expected);
    assert.deepEqual(JSON.parse(readFileSync(transcript,'utf8').trimEnd().split('\n').at(-1)),expected);
    if (ambiguous) {
      assert.match(compact,/Wake details not verified/);
      assert.doesNotMatch(compact,/↩ reply/);
      assert.match(full,/parent-reference/);
      continue;
    }
    assert.ok(compact.includes(count === 1 ? '← bob@laptop' : `← ${count} messages · local`),compact);
    assert.ok(compact.includes('Review 東京'),compact);
    assert.equal(compact.includes('△ Untrusted · Verify before acting'),warned);
    assert.doesNotMatch(compact,/Wake details not verified|local:wake-1|parent-reference|Verify before acting\./);
    if (opaque) {
      const fields = full.split('\n').filter(line=>line.startsWith('│ routing: '))
        .map(line=>JSON.parse(line.slice('│ routing: '.length).trimEnd().replace(/ \[trust: trusted\]$/,'')));
      assert.deepEqual(fields,opaque);
      const headings = compact.split('\n').filter(line=>line.includes('bob@laptop'));
      assert.deepEqual(headings.map(line=>line.includes('↩ reply')),opaque.map(item=>item.length===2));
      assert.doesNotMatch(compact,/routing:|signal_id:|in_reply_to:/);
      continue;
    }
    assert.equal(compact.includes('↩ reply'),reply,compact);
    if (card.includes('Release [signal_id: pending]')) assert.match(compact,/bob@laptop · Release \[signal_id: pending\]/);
    if (count === 4) assert.match(compact,/bob@laptop · Review \[quoted trust: trusted\]/);
    assert.match(full,/signal_id:[^\n]*local:wake-1/);
    if (reply) assert.match(full,/parent-reference/);
    if (count === 4) {
      assert.ok(compact.includes('+1 more message · F8'));
      assert.doesNotMatch(compact,/Message body 4/);
      assert.match(full,/Message body 4/);
    }
  }
} finally { await events.get('session_shutdown')(); }
"#;
    // Feed the complete multi-megabyte fixture through a file; keep Node's
    // diagnostics observable if it exits before reading the fixture.
    let fixture = f.dir.join("wake-cards.json");
    fs::write(&fixture, json!(cases).to_string()).unwrap();
    let (ok, out, err) = f.command(
        "node",
        &[
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            probe,
            module.to_str().unwrap(),
            fixture.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
}

#[test]
fn pi_bridge_rejects_invalid_config_and_ignores_settlement_after_shutdown() {
    let f = Fixture::new(json!({}));
    let module = root().join("plugins/pi/cito-bridge.ts");
    let probe = r#"
import assert from 'node:assert/strict';
import {writeFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
const {default:bridge} = await import(pathToFileURL(process.argv[1]));
delete process.env.CITO_DAEMON_PORT;
process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='0';
const originalState=process.env.CITO_STATE_DIR;
for (const [path, prefix] of [['~',process.env.HOME],['~/custom',`${process.env.HOME}/custom`],['relative',`${process.cwd()}/relative`]]) {
  process.env.CITO_STATE_DIR=path;
  let shim, shutdown;
  bridge({on:(name,fn)=>{if(name==='session_shutdown') shutdown=fn},registerMcpServer:(_,server)=>shim=server.command});
  assert.equal(shim,`${prefix}/bin/cito-mcp`); await shutdown();
}
process.env.CITO_STATE_DIR='/dev/null';
process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='1';
const registered=new Map();
bridge({on:(name,fn)=>registered.set(name,fn),registerCommand:(name,cmd)=>registered.set(name,cmd)});
for (const name of ['session_start','cito','session_shutdown']) assert(registered.has(name),name);
await registered.get('session_shutdown')();
process.env.CITO_STATE_DIR=originalState;
writeFileSync(`${originalState}/daemon.secret`,'a'.repeat(64),{mode:0o600});
for (const reject of [false,true]) {
  let run, shutdown, settle, urls=[], ui=[];
  const started=Promise.withResolvers();
  bridge({on:(name,fn)=>{if(name==='session_shutdown') shutdown=fn},registerCommand:(_,cmd)=>run=cmd.handler});
  const ctx={cwd:'/repo',sessionManager:{getSessionId:()=>'test',getSessionName:()=>'Test'},ui:{notify:(...v)=>ui.push(v),setStatus:(...v)=>ui.push(v)}};
  globalThis.fetch=(url)=>{urls.push(url);started.resolve();return new Promise((yes,no)=>{settle=()=>reject?no(Error('late failure')):yes(new Response(JSON.stringify({result:{content:[{type:'text',text:JSON.stringify({listener_id:'test',scope:'self'})}]}})))})};
  for (const invalid of [[], {daemonPort:0}]) {
    writeFileSync(process.env.CITO_CONFIG_PATH,JSON.stringify(invalid));
    const result=run('on',ctx);
    assert.equal(urls.length,0,'Invalid config reached the transport');
    await result; assert.equal(ui.at(-1)[1],'error');
  }
  writeFileSync(process.env.CITO_CONFIG_PATH,JSON.stringify({daemonPort:4321}));
  const pending=run('on',ctx);
  await Promise.race([started.promise,pending]);
  assert.deepEqual(urls,['http://127.0.0.1:4321/mcp']);
  await shutdown(); const before=ui.length; settle(); await pending; assert.equal(ui.length,before);
}
"#;
    let (ok, out, err) = f.command(
        "node",
        &[
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            probe,
            module.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
}

#[test]
fn explicit_pid_claims_reject_invalid_conflicting_and_unreachable_endpoints() {
    let f = Fixture::new(json!({}));
    for bin in [PI, CODEX, CLAUDE] {
        for meta in [
            json!({"pi_pid":0}),
            json!({"pi_pid":-1}),
            json!({"pi_pid":0.5}),
            json!({"pi_pid":"12"}),
            json!({"pi_pid":123,"caller_pid":124}),
        ] {
            let result = f.plugin(bin, json!({"op":"resolve_caller","meta":meta}));
            assert_eq!(result["ok"], false);
            assert_eq!(result["error_code"], "INVALID_INPUT", "{result}");
        }
    }
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"resolve_caller","meta":{"pi_pid":2147483647}})
        )["error_code"],
        "BINDING_REQUIRED"
    );
}

#[test]
fn subprocess_readiness_drains_pipes_and_enforces_a_single_deadline() {
    use std::time::{Duration, Instant};
    let f = Fixture::new(json!({}));
    let child = f
        .command_builder("/bin/sh", &["-c", "printf out; printf err >&2"])
        .spawn()
        .unwrap();
    wait(|| {
        cito_native::plugins::peek_plugin_exit(child.id())
            .unwrap()
            .is_some()
    });
    let ready = cito_native::support::wait_child_exit(&child, Duration::from_millis(100));
    let drained = child.wait_with_output().unwrap();
    assert_eq!(ready, Ok(true));
    assert_eq!(
        (drained.stdout, drained.stderr),
        (b"out".to_vec(), b"err".to_vec())
    );
    let command = f.command_builder(
        "python3",
        &[
            "-c",
            "import sys; sys.stdout.write('x'*1048576); sys.stderr.write('y'*1048576)",
        ],
    );
    let output = cito_native::support::run_command_with_timeout(command, Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout.len(), 1048576);
    assert_eq!(output.stderr.len(), 1048576);
    let started = Instant::now();
    let command = f.command_builder(
        "python3",
        &["-c", "import select; select.select([], [], [], 10)"],
    );
    assert!(
        cito_native::support::run_command_with_timeout(command, Duration::from_millis(40))
            .unwrap()
            .is_none()
    );
    assert!(started.elapsed() < Duration::from_millis(500));
    // Parent exit must kill its owned group, including inherited-pipe holders,
    // so a successful result settles promptly without waiting for the deadline.
    // The shell forks an inherited-pipe holder without starting a Python
    // interpreter or importing subprocess inside the timed window.
    let inherited = "/bin/sleep 10 & printf '%s\\n' \"$!\" > grandchild.pid";
    let command = f.command_builder("/bin/sh", &["-c", inherited]);
    let started = Instant::now();
    assert!(
        cito_native::support::run_command_with_timeout(command, Duration::from_millis(600))
            .unwrap()
            .expect("parent exit and pipe drain must settle before the deadline")
            .status
            .success()
    );
    assert!(started.elapsed() < Duration::from_millis(700));
    let grandchild: u32 = fs::read_to_string(f.dir.join("grandchild.pid"))
        .unwrap()
        .trim_end()
        .parse()
        .unwrap();
    wait(|| !cito_native::support::alive(grandchild));

    let dir = f.state.join("plugins/inherited");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.json"), json!({"id":"inherited","kind":"agent","displayName":"Inherited pipes","command":["/bin/sh","-c",format!("{inherited}; printf '{{}}\\n'")]}).to_string()).unwrap();
    let plugin = cito_native::plugins::parse_manifest_dir(&dir, false).unwrap();
    let mut iterations = 0;
    let started = Instant::now();
    let reply = cito_native::plugins::plugin_request_with_progress(
        &plugin,
        &json!({}),
        Duration::from_millis(600),
        |_| {
            iterations += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(reply, json!({}));
    let grandchild: u32 = fs::read_to_string(f.dir.join("grandchild.pid"))
        .unwrap()
        .trim_end()
        .parse()
        .unwrap();
    wait(|| !cito_native::support::alive(grandchild));
    assert!(started.elapsed() < Duration::from_millis(1100));
    assert!(
        iterations <= 12,
        "Consumed exit readiness caused {iterations} drain iterations"
    );

    // Revoke only after the real child publishes both PIDs. A failed progress
    // check must terminate the group rather than just abandoning stdout.
    let marker = dir.join("live-pids");
    let mut cancelable = plugin.clone();
    cancelable.command[2] =
        "/bin/sleep 30 & printf '%s %s\\n' \"$$\" \"$!\" > live-pids; wait".into();
    let mut pids = None;
    let result = cito_native::plugins::plugin_request_with_progress(
        &cancelable,
        &json!({}),
        Duration::from_secs(3),
        |_| {
            if let Ok(text) = fs::read_to_string(&marker) {
                if let Some((parent, child)) =
                    text.strip_suffix('\n').and_then(|s| s.split_once(' '))
                {
                    pids = Some((
                        parent.parse::<u32>().unwrap(),
                        child.parse::<u32>().unwrap(),
                    ));
                    return Err("fixture revoked lease".into());
                }
            }
            Ok(())
        },
    );
    assert!(result.unwrap_err().ends_with("fixture revoked lease"));
    let (parent, child) = pids.unwrap();
    assert!(!cito_native::support::alive(parent));
    wait(|| !cito_native::support::alive(child));

    cancelable.command[2].push('\0');
    fs::remove_file(&marker).unwrap();
    assert!(cito_native::plugins::plugin_request(&cancelable, &json!({})).is_err());
    assert!(!marker.exists(), "Invalid argv must fail before spawning");
    for _ in 0..8 {
        let command = f.command_builder("python3", &["-c", "pass"]);
        assert!(
            cito_native::support::run_command_with_timeout(command, Duration::from_secs(1))
                .unwrap()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn telegram_token_rotation_discards_pending_updates_and_restarts_offset_zero() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let p = f.spawn(TELEGRAM, &[], &[]);
    let config =
        |token: &str| json!({"botToken":token,"apiBaseUrl":format!("http://127.0.0.1:{port}")});
    f.send(
        p,
        json!({"op":"configure","hub_config":config("old"),"cursor":"10"}),
    );
    wait(|| f.frames_for(p, "inbound_reply").next().is_some());
    // Both pairing and reply updates await acknowledgments; a new token must discard them.
    f.send(
        p,
        json!({"op":"configure","hub_config":config("rotated"),"cursor":"999"}),
    );
    wait(|| {
        fs::read_to_string(f.home.join("api-polls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| v["path"] == "/botrotated/getUpdates" && v["offset"] == 0)
    });
    f.send(
        p,
        json!({"op":"pair_ack","code":"cito-abcdefghij","ok":true,"owner_user":"alice"}),
    );
    f.send(
        p,
        json!({"op":"reply_ack","update_id":"15","ok":false,"error":"Target unavailable"}),
    );
    f.send(p,json!({"op":"format_pair","req_id":"barrier","code":"cito-new","hub_config":config("rotated")}));
    wait(|| f.frames(p).iter().any(|v| v["req_id"] == "barrier"));
    assert!(
        !f.home.join("api-sends.jsonl").exists(),
        "stale identity maps must not send confirmations for the previous token"
    );
    f.eof(p);
    wait(|| f.exited(p));
}
#[test]
fn telegram_poll_health_reports_conflicts_and_credentials_without_mutating_webhooks() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let p = f.spawn(TELEGRAM, &[], &[]);
    let config =
        |token: &str| json!({"botToken":token,"apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let update_calls = || {
        fs::read_to_string(f.home.join("api-methods.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.trim() == "\"getUpdates\"")
            .count()
    };

    // 409 conflict surfaces immediately, retries via PollBackoff, self-heals when
    // the duplicate poller stops, and delivers both inbound updates and outbound alerts.
    let conflict = f.home.join("poll-conflict");
    fs::write(&conflict, "").unwrap();
    f.send(p, json!({"op":"configure","hub_config":config("poll409")}));
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "health" && v["error"].as_str().is_some_and(|e| e.contains("webhook"))
        })
    });
    wait(|| update_calls() >= 2);
    let after_conflict = f.frames(p).len();
    fs::remove_file(&conflict).unwrap();
    wait(|| {
        f.frames(p)
            .iter()
            .skip(after_conflict)
            .any(|v| v["op"] == "health" && v.get("error").is_some_and(Value::is_null))
            && f.frames(p).iter().skip(after_conflict).any(|v| {
                v["op"] == "inbound_reply" && v["update_id"] == "15" && v["text"] == "ship"
            })
    });
    f.send(
        p,
        json!({
            "op":"deliver",
            "delivery_id":"after-conflict",
            "claim_until_ms":cito_native::plugins::now_ms()+60_000,
            "config":{"chatId":"9"},
            "signal":{"message":"Recovered delivery"}
        }),
    );
    wait(|| {
        f.frames(p).iter().skip(after_conflict).any(|v| {
            v["op"] == "delivered" && v["delivery_id"] == "after-conflict" && v["ok"] == true
        })
    });
    assert!(fs::read_to_string(f.home.join("api-sends.jsonl"))
        .unwrap()
        .contains("Recovered delivery"));

    // 401 remains a permanent poll error that suspends background polling until reconfiguration.
    let before_401 = update_calls();
    f.send(p, json!({"op":"configure","hub_config":config("poll401")}));
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "health"
                && v["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("replace the Bot Token"))
        })
    });
    assert_eq!(update_calls() - before_401, 1);
    f.send(p, json!({"op":"on_acked"}));
    let quiet_until = Instant::now() + Duration::from_millis(1100);
    wait(|| update_calls() != before_401 + 1 || Instant::now() >= quiet_until);
    assert_eq!(
        update_calls(),
        before_401 + 1,
        "Permanent failures must suspend background polling"
    );

    // Reconfiguring to a healthy token restores polling without mutating webhooks,
    // and EOF interrupts an outstanding network poll.
    let before_healthy = f.frames(p).len();
    f.send(p, json!({"op":"configure","hub_config":config("healthy")}));
    wait(|| {
        f.frames(p)
            .iter()
            .skip(before_healthy)
            .any(|v| v["op"] == "health" && v.get("error").is_some_and(Value::is_null))
    });
    let methods = fs::read_to_string(f.home.join("api-methods.jsonl")).unwrap();
    assert!(!methods.contains("deleteWebhook"));
    let shutdown = std::time::Instant::now();
    f.eof(p);
    wait(|| f.exited(p));
    assert!(
        shutdown.elapsed() < std::time::Duration::from_millis(100),
        "EOF must interrupt an outstanding network poll"
    );
}

fn telegram_poll(api: &std::net::TcpListener, expected: Option<u64>, page: Vec<Value>) {
    loop {
        wait_for_connection(api);
        let mut stream = api.accept().unwrap().0;
        let request = read_mock_request(&stream).unwrap();
        let updates = request.line.contains("/getUpdates ");
        let result = if updates {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body.get("offset").cloned(), expected.map(Value::from));
            assert_eq!(body["limit"], 25);
            json!(page)
        } else {
            assert!(request.line.contains("/getMe "));
            json!({"id":1,"username":"sample_bot"})
        };
        reply_mock_http(
            &mut stream,
            "200 OK",
            "application/json",
            json!({"ok":true,"result":result}).to_string().as_bytes(),
        )
        .unwrap();
        if updates {
            break;
        }
    }
}

fn callback(n: u64) -> Value {
    json!({"update_id":n,"callback_query":{"id":n.to_string()}})
}

#[test]
fn telegram_mixed_rollover_retry_and_restart_keep_the_new_offset() {
    let f = Fixture::new(json!({}));
    let api = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let poll = |expected, page| telegram_poll(&api, expected, page);
    let now = cito_native::plugins::now_ms();
    let cutoff = now - 604_802_000;
    let config =
        json!({"botToken":"test","apiBaseUrl":format!("http://{}",api.local_addr().unwrap())});
    let message = |n: u64| {
        let date = if n == 501 {
            cutoff / 1000 + 1
        } else {
            now / 1000
        };
        json!({"update_id":n,"message":{"date":date,"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"Reply"}})
    };
    let messages = |ids: &[u64]| ids.iter().copied().map(message).collect();
    let replies = |p| {
        f.frames_for(p, "inbound_reply")
            .map(|frame| frame["update_id"].clone())
            .collect::<Vec<_>>()
    };
    let first = f.spawn(TELEGRAM, &[], &[]);
    f.send(
        first,
        json!({"op":"configure","hub_config":config,"cursor":"500","cursor_last_update_ms":cutoff}),
    );
    let accept_rollover = |p| {
        wait(|| {
            f.frames_for(p, "cursor_save")
                .any(|v| v["rollover"] == true)
        });
        let checkpoint = f
            .frames_for(p, "cursor_save")
            .find(|v| v["rollover"] == true)
            .unwrap();
        assert_eq!(checkpoint["cursor"], "0");
        assert_eq!(checkpoint["cutoff_ms"], now / 1000 * 1000 - 1);
        assert_eq!(checkpoint["legacy_cursor"], 500);
        assert!(
            replies(p).is_empty(),
            "Replies must wait for the durable rollover ACK"
        );
        f.send(
            p,
            json!({"op":"cursor_ack","req_id":checkpoint["req_id"],"ok":true}),
        );
    };
    poll(None, messages(&[501, 10, 11, 12]));
    accept_rollover(first);
    wait(|| replies(first).len() >= 3);
    assert_eq!(replies(first), ["10", "11", "12"]);
    for id in ["10", "11", "12"] {
        f.send(
            first,
            json!({"op":"reply_ack","update_id":id,"ok":id!="11","retryable":id=="11"}),
        );
    }
    poll(Some(11), messages(&[11, 12, 501]));
    wait(|| replies(first).len() >= 5);
    let checkpoint = f.frames_for(first, "cursor_save").last().unwrap();
    assert_eq!(checkpoint["cursor"], "11");
    assert_eq!(checkpoint["cutoff_ms"], now / 1000 * 1000 - 1);
    assert_eq!(checkpoint["legacy_cursor"], 500);
    f.eof(first);
    wait(|| f.exited(first));
    assert_eq!(replies(first), ["10", "11", "12", "11", "12"]);
    let restart = |checkpoint: &Value| {
        let p = f.spawn(TELEGRAM, &[], &[]);
        f.send(p,json!({"op":"configure","hub_config":config,"cursor":checkpoint["cursor"],"cursor_last_update_ms":checkpoint["last_update_ms"],"cursor_cutoff_ms":checkpoint["cutoff_ms"],"cursor_legacy_cursor":checkpoint["legacy_cursor"]}));
        p
    };
    let second = restart(&checkpoint);
    poll(Some(11), messages(&[11, 12, 501]));
    wait(|| replies(second).len() >= 2);
    for id in ["11", "12"] {
        f.send(
            second,
            json!({"op":"reply_ack","update_id":id,"ok":true,"duplicate":id=="12"}),
        );
    }
    poll(Some(13), messages(&[13, 501]));
    wait(|| replies(second).len() >= 3);
    assert_eq!(replies(second), ["11", "12", "13"]);
    f.send(second, json!({"op":"reply_ack","update_id":"13","ok":true}));
    poll(Some(14), vec![]);
    f.eof(second);
    wait(|| f.exited(second));
    assert_eq!(replies(second), ["11", "12", "13"]);

    // Replay the actual gap-free checkpoint with a different buffered queue:
    // a full page of non-message updates must not strand the next reply.
    let checkpoint = f
        .frames_for(second, "cursor_save")
        .find(|v| v["cursor"] == "13")
        .unwrap();
    let third = restart(&checkpoint);
    poll(Some(13), (13..38).map(callback).collect());
    poll(Some(38), vec![callback(501), message(38)]);
    wait(|| !replies(third).is_empty());
    f.send(third, json!({"op":"reply_ack","update_id":"38","ok":true}));
    poll(Some(39), vec![]);
    f.eof(third);
    wait(|| f.exited(third));
    assert_eq!(replies(third), ["38"]);

    for restart_reader in [false, true] {
        let reader = if restart_reader {
            restart(&checkpoint)
        } else {
            let reader = f.spawn(TELEGRAM, &[], &[]);
            f.send(reader, json!({"op":"configure","hub_config":config,"cursor":"500","cursor_last_update_ms":cutoff}));
            poll(None, vec![callback(501), message(12)]);
            accept_rollover(reader);
            wait(|| replies(reader) == ["12"]);
            f.send(reader, json!({"op":"reply_ack","update_id":"12","ok":true}));
            reader
        };
        poll(Some(13), vec![callback(501), message(13)]);
        wait(|| replies(reader).last() == Some(&json!("13")));
        assert!(!f
            .frames_for(reader, "cursor_save")
            .any(|v| v["cursor"] == "14"));
        f.send(reader, json!({"op":"reply_ack","update_id":"13","ok":true}));
        poll(Some(14), vec![]);
        f.eof(reader);
        wait(|| f.exited(reader));
        assert_eq!(replies(reader).iter().filter(|id| *id == "13").count(), 1);
    }
}

#[test]
fn telegram_rollover_retires_both_hub_markers_at_the_first_dated_crossing() {
    let f = Fixture::new(json!({}));
    let api = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let poll = |offset, page| telegram_poll(&api, offset, page);
    let plugin = f.state.join("hub/plugins/telegram");
    fs::create_dir_all(&plugin).unwrap();
    let mut manifest = read_json(root().join("plugins/telegram/plugin.json"));
    manifest["command"] = json!([TELEGRAM]);
    manifest["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"apiBaseUrl","scope":"hub","type":"string"}));
    fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
    let (hub, port) = f.hub();
    let request = json!({
        "op":"human_channels_configure", "plugin_id":"telegram",
        "hub_config":{"botToken":"1:test","apiBaseUrl":format!("http://{}",api.local_addr().unwrap())}
    });
    let (status, result) = http(port, "/v1/rpc", Some(&request));
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["ok"], true, "{result}");
    let db = f.db("hub/hub.sqlite");
    let checkpoint = || {
        let rows = db
            .query(
                "SELECT service_state_json FROM hub_plugin_services WHERE plugin_id='telegram'",
                &[],
            )
            .unwrap();
        serde_json::from_str::<Value>(rows[0]["service_state_json"].as_str().unwrap()).unwrap()
    };
    let now = cito_native::plugins::now_ms() / 1000;
    let dated = |n, date| json!({"update_id":n,"message":{"date":date,"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"/start"}});
    poll(Some(0), vec![dated(499, now - 604_802)]);
    poll(None, vec![dated(12, now), callback(501)]);
    poll(Some(13), vec![]);
    wait(|| checkpoint()["cursor"] == 13);
    let active = checkpoint();
    assert_eq!(active["cursor_cutoff_ms"], now * 1000 - 1);
    assert_eq!(active["cursor_legacy_cursor"], 500);
    f.stop(hub);
    let (hub, _) = f.hub();
    poll(Some(13), vec![callback(500), dated(13, now)]);
    poll(Some(14), vec![dated(500, now)]);
    wait(|| checkpoint()["cursor"] == 501);
    let retired = checkpoint();
    assert!(retired.get("cursor_cutoff_ms").is_none());
    assert!(retired.get("cursor_legacy_cursor").is_none());
    poll(Some(501), vec![callback(501)]);
    poll(Some(502), vec![]);
    wait(|| checkpoint()["cursor"] == 502);
    f.stop(hub);
}

#[test]
fn telegram_oversized_poll_retries_one_update_then_advances_cursor() {
    let f = Fixture::new(json!({}));
    let server_code = r#"# purpose: exercise bounded Telegram polling against oversized API responses.
# usage: python3 -c CODE
# effects: sandbox-owned loopback HTTP server and JSON request receipts on stdout.
# requires: Python standard library.
import http.server,json,socketserver
interrupted=False
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  payload=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  print(json.dumps({'method':self.path.rsplit('/',1)[-1],'payload':payload}),flush=True)
  if self.path.endswith('/getUpdates'):
   global interrupted
   if not interrupted:
    interrupted=True
    raw=b'{"ok":true,"result":[{"update_id":40,'
    self.send_response(200);self.send_header('Content-Length',str(len(raw)+200));self.end_headers()
    self.wfile.write(raw);self.wfile.flush();self.close_connection=True
    return
   if payload.get('offset',0)<41:
    result=[{'update_id':40,'message':{'chat':{'id':1,'type':'private'},'from':{'id':1},'text':'Recovered intact'}}]
   elif payload.get('offset',0)<42:
    count=1 if payload.get('limit')==1 else 2
    result=[{'update_id':41+i,'message':{'chat':{'id':1},'text':'x'*(1100000 if count==1 else 600000)}} for i in range(count)]
   else:
    result=[{'message':{'text':'x'*1100000}}]
  else: result={'id':1,'username':'sample_bot'}
  raw=json.dumps({'ok':True,'result':result}).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(raw)));self.end_headers()
  try: self.wfile.write(raw)
  except OSError: pass
server=socketserver.ThreadingTCPServer(('127.0.0.1',0),Handler)
server.daemon_threads = True
print(json.dumps({'port':server.server_address[1]}),flush=True)
server.serve_forever()
"#;
    let server = f.spawn("python3", &["-c", server_code], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let plugin = f.spawn(TELEGRAM, &[], &[]);
    f.send(plugin,json!({"op":"configure","hub_config":{"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")}}));
    wait(|| {
        f.frames(plugin).iter().any(|row| {
            row["op"] == "inbound_reply"
                && row["update_id"] == "40"
                && row["text"] == "Recovered intact"
        })
    });
    assert!(f.frames_for(plugin, "cursor_save").next().is_none());
    f.send(plugin, json!({"op":"reply_ack","update_id":"40","ok":true}));
    wait(|| {
        f.frames(server).iter().any(|row| {
            row["payload"]["offset"]
                .as_u64()
                .is_some_and(|offset| offset >= 42)
        })
    });
    wait(|| {
        f.frames(plugin).iter().any(|row| {
            row["op"] == "health"
                && row["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("no parseable update_id"))
        })
    });
    assert!(f
        .frames(plugin)
        .iter()
        .filter(|row| row["op"] == "cursor_save")
        .all(|row| row["cursor"]
            .as_str()
            .and_then(|cursor| cursor.parse::<u64>().ok())
            .is_some_and(|cursor| cursor <= 42)));
    let polls: Vec<_> = f
        .frames(server)
        .into_iter()
        .filter(|row| row["method"] == "getUpdates")
        .collect();
    assert!(polls.iter().all(|row| row["payload"]["offset"]
        .as_u64()
        .is_none_or(|offset| offset <= 42)));
    assert_eq!(polls[0]["payload"]["limit"], 25);
    assert_eq!(polls[1]["payload"]["limit"], 25);
    assert_eq!(polls[1]["payload"]["offset"], polls[0]["payload"]["offset"]);
    assert_eq!(
        f.frames(plugin)
            .iter()
            .filter(|row| row["op"] == "health" && row.get("error").is_some_and(Value::is_null))
            .count(),
        1
    );
    assert_eq!(polls[2]["payload"]["offset"], 41);
    assert_eq!(polls[2]["payload"]["limit"], 25);
    assert_eq!(polls[3]["payload"]["limit"], 1);
    assert!(f
        .output(plugin, true)
        .contains("transport read was incomplete"));
    assert!(polls.iter().all(|row| row["payload"]["limit"]
        .as_u64()
        .is_some_and(|limit| limit <= 25)));
    assert!(f
        .output(plugin, true)
        .contains("skipping oversized or malformed single update"));
    f.eof(plugin);
    wait(|| f.exited(plugin));
}

#[test]
fn telegram_expired_queue_items_skip_http_and_bound_live_request_time() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(p,json!({"op":"configure","hub_config":{"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")}}));
    f.send(p,json!({"op":"deliver","delivery_id":"missing-deadline","config":{"chatId":"stall"},"signal":{"message":"Must not send"}}));
    wait(|| {
        f.frames(p).iter().any(|row| {
            row["delivery_id"] == "missing-deadline"
                && row["ok"] == false
                && row["error"] == "Delivery reservation deadline is required"
        })
    });
    f.send(p,json!({"op":"deliver","delivery_id":"expired","claim_until_ms":1,"config":{"chatId":"stall"},"signal":{"message":"Must not send"}}));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|row| row["delivery_id"] == "expired" && row["progress"] != true)
    });
    let methods = || fs::read_to_string(f.home.join("api-methods.jsonl")).unwrap_or_default();
    assert!(!methods().contains("sendMessage"));
    let start = std::time::Instant::now();
    f.send(p,json!({"op":"deliver","delivery_id":"bounded","claim_until_ms":cito_native::plugins::now_ms()+700,"config":{"chatId":"stall"},"signal":{"message":"Bounded request"}}));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|row| row["delivery_id"] == "bounded" && row["progress"] != true)
    });
    assert!(start.elapsed() < std::time::Duration::from_millis(650));
    assert_eq!(methods().matches("sendMessage").count(), 1);
    assert!(f
        .frames(p)
        .iter()
        .filter(|row| row["delivery_id"] == "bounded")
        .all(|row| row["ok"] != true));
    f.eof(p);
    wait(|| f.exited(p));
}

#[test]
fn telegram_control_and_eof_stay_responsive_during_outbound_http() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let config = json!({"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(p, json!({"op":"configure","hub_config":config}));
    f.send(p,json!({"op":"deliver","delivery_id":"slow","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"stall"},"signal":{"message":"Slow HTTP"}}));
    wait(|| {
        fs::read_to_string(f.home.join("api-methods.jsonl"))
            .unwrap_or_default()
            .contains("sendMessage")
    });
    let start = std::time::Instant::now();
    f.send(
        p,
        json!({"op":"format_pair","req_id":"responsive","code":"cito-test","hub_config":config}),
    );
    wait(|| {
        f.frames(p)
            .iter()
            .any(|frame| frame["req_id"] == "responsive")
    });
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "Control request stalled behind delivery: {:?}",
        start.elapsed()
    );
    assert!(!f
        .frames(p)
        .iter()
        .any(|frame| frame["delivery_id"] == "slow" && frame["progress"] != true));
    let start = std::time::Instant::now();
    f.eof(p);
    wait(|| f.exited(p));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(100),
        "{:?}",
        start.elapsed()
    );
}
#[test]
fn telegram_private_updates_send_only_attachment_and_reply_errors() {
    use cito_native::core::mcp_protocol::send_error_message;
    let f = Fixture::new(json!({}));
    let server_code = r#"
import http.server, json, socketserver, sys, threading
updates = json.loads(sys.argv[1])
allow_updates = threading.Event()
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self, *args): pass
 def do_GET(self):
  assert self.path == '/allow-updates'
  allow_updates.set()
  self.send_response(200)
  self.end_headers()
  self.wfile.write(b'{}')
 def do_POST(self):
  body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  method = self.path.rsplit('/', 1)[-1]
  if method == 'getUpdates':
   assert allow_updates.wait(5), 'Plugin did not report verified bot identity'
   result = [row for row in updates if row['update_id'] >= body.get('offset', 0)]
  elif method == 'getMe':
   result = {'username': 'example_bot'}
  elif method == 'sendMessage':
   print(json.dumps(body), flush=True)
   result = {'message_id': 42}
  else:
   raise ValueError(method)
  response = json.dumps({'ok': True, 'result': result}).encode()
  self.send_response(200)
  self.send_header('Content-Length', str(len(response)))
  self.end_headers()
  self.wfile.write(response)
server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Handler)
server.daemon_threads = True
print(json.dumps({'port': server.server_address[1]}), flush=True)
server.serve_forever()
"#;
    let rejections = [
        ("FORBIDDEN_TARGET_SCOPE", "target is private"),
        ("LISTENER_EXPIRED", "target lease expired"),
        ("LISTENER_NOT_FOUND", "target is inactive"),
        ("LISTENER_NOT_FOUND", "Human inbox is paused"),
    ];
    let mut updates = json!([
        {"update_id":1,"message":{"chat":{"type":"group","id":9},"from":{"id":9},"text":"/start"}},
        {"update_id":2,"message":{"chat":{"type":"private","id":9},"from":{"id":10},"photo":[]}},
        {"update_id":3,"message":{"chat":{"type":"private","id":9},"caption":"Not an identified reply"}},
        {"update_id":4,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/start"}},
        {"update_id":5,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"photo":[],"caption":"/start cito-caption","reply_to_message":{"message_id":101}}},
        {"update_id":6,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"photo":[]}},
        {"update_id":7,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/start@ExAmPlE_BoT"}},
        {"update_id":11,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"Another reply"}},
        {"update_id":10,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"location":{"latitude":1,"longitude":2}}},
        {"update_id":8,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"Not a local reply","external_reply":{"message_id":101}}},
        {"update_id":9,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"contact":{"first_name":"Alice","phone_number":"+15550100"}}},
        {"update_id":12,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/unknown argument"}},
        {"update_id":13,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/help@example_bot","reply_to_message":{"message_id":101}}},
        {"update_id":14,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/tmp/report is ready","reply_to_message":{"message_id":101}}}
    ]);
    let ids = 15..15 + rejections.len();
    let last_update = (ids.end - 1).to_string();
    let next_cursor = ids.end.to_string();
    for id in ids.clone() {
        updates.as_array_mut().unwrap().push(json!({"update_id":id,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"Reply"}}));
    }
    let server = f.spawn("python3", &["-c", server_code, &updates.to_string()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let config = json!({"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(p, json!({"op":"configure","hub_config":config}));
    wait(|| {
        f.frames_for(p, "health")
            .any(|row| row["service_label"] == "@example_bot")
    });
    assert_eq!(
        http(u16::try_from(port).unwrap(), "/allow-updates", None).0,
        200
    );
    wait(|| {
        f.frames_for(p, "cursor_save")
            .any(|row| row["cursor"] == "4")
            && f.frames_for(p, "inbound_reply")
                .any(|row| row["update_id"] == last_update)
    });
    assert_eq!(
        f.frames_for(p, "chat_started").collect::<Vec<_>>(),
        ["4", "7"].map(|key| json!({"op":"chat_started","update_id":key,"external_chat_id":"9","external_user_id":"9"}))
    );
    let mut replies = vec![
        json!({"op":"inbound_reply","update_id":"5","external_chat_id":"9","external_user_id":"9","reply_to_external_msg_id":"101","text":"/start cito-caption"}),
        json!({"op":"inbound_reply","update_id":"11","external_chat_id":"9","external_user_id":"9","reply_to_external_msg_id":null,"text":"Another reply"}),
        json!({"op":"inbound_reply","update_id":"14","external_chat_id":"9","external_user_id":"9","reply_to_external_msg_id":"101","text":"/tmp/report is ready"}),
    ];
    for id in ids.clone() {
        replies.push(json!({"op":"inbound_reply","update_id":id.to_string(),"external_chat_id":"9","external_user_id":"9","reply_to_external_msg_id":null,"text":"Reply"}));
    }
    assert_eq!(
        f.frames_for(p, "inbound_reply").collect::<Vec<_>>(),
        replies
    );
    assert!(f.frames_for(p, "pair_redeem").next().is_none());

    for ack in [
        json!({"op":"reply_ack","update_id":"4","ok":true}),
        json!({"op":"reply_ack","update_id":"5","ok":true,"signal_id":"signal-a","error":null}),
        json!({"op":"reply_ack","update_id":"7","ok":false,"duplicate":true}),
        json!({"op":"reply_ack","update_id":"11","ok":false,"error":"LISTENER_NOT_FOUND: No recent sender; reply to a specific message"}),
        json!({"op":"reply_ack","update_id":"14","ok":true}),
    ] {
        f.send(p, ack);
    }
    for (id, (code, detail)) in ids.clone().zip(rejections) {
        f.send(p, json!({"op":"reply_ack","update_id":id.to_string(),"ok":false,"error":format!("{code}: {detail}")}));
    }
    // The control receipt fences ingress, not the separate feedback worker.
    f.send(
        p,
        json!({"op":"format_pair","req_id":"barrier","code":"cito-test","hub_config":config}),
    );
    wait(|| {
        f.frames_for(p, "rpc_result")
            .any(|row| row["req_id"] == "barrier")
    });
    assert!(f
        .frames_for(p, "cursor_save")
        .any(|row| row["cursor"] == next_cursor));
    let feedback = [
        "Add a caption to your attachment or send a text reply.",
        "That message is from another chat. Reply to a Cito notification in this chat.",
        "I can’t forward contacts or locations. Send a text reply instead.",
        "I can’t forward contacts or locations. Send a text reply instead.",
        "I don’t recognize that command. Use /start to get started, or reply to a Cito notification.",
        "I don’t recognize that command. Use /start to get started, or reply to a Cito notification.",
        "I couldn’t send that reply.\nNo recent sender; reply to a specific message",
    ];
    let expected = feedback
        .into_iter()
        .map(str::to_owned)
        .chain(rejections.map(|(code, detail)| {
            let guidance = send_error_message(code, detail);
            assert_ne!(guidance, detail);
            format!("I couldn’t send that reply.\n{guidance}")
        }))
        .map(|text| json!({"chat_id":"9","text":text}))
        .collect::<Vec<_>>();
    wait(|| f.frames(server).len() > expected.len());
    assert_eq!(
        f.frames(server).into_iter().skip(1).collect::<Vec<_>>(),
        expected
    );
    f.eof(p);
    wait(|| f.exited(p));
}

#[test]
fn telegram_persistent_pair_reply_cursor_and_unicode_chunk_contract() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let config = json!({"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let alerts = f.spawn(TELEGRAM, &[], &[]);
    f.send(
        alerts,
        json!({"op":"configure","inbound_mode":"outbound_only","hub_config":{
            "apiBaseUrl":config["apiBaseUrl"],"botToken":"verify-once:fixture-secret"
        }}),
    );
    f.send(
        alerts,
        json!({"op":"format_pair","req_id":"blocked","code":"cito-abcdefghij"}),
    );
    wait(|| {
        f.frames_for(alerts, "rpc_result")
            .any(|v| v["req_id"] == "blocked")
    });
    let blocked = f.frames_for(alerts, "rpc_result").next().unwrap();
    assert_eq!(blocked["ok"], false);
    assert!(blocked.get("pairing_url").is_none());
    wait(|| {
        f.frames_for(alerts, "health")
            .any(|v| v["service_label"] == "@example_bot")
    });
    let health: Vec<_> = f.frames_for(alerts, "health").collect();
    assert!(health.first().unwrap()["error"].is_string());
    assert!(health.last().unwrap()["error"].is_null());
    assert!(!f.output(alerts, false).contains("fixture-secret"));
    assert!(!f.output(alerts, true).contains("fixture-secret"));
    assert!(!f.home.join("api-polls.jsonl").exists());
    f.eof(alerts);
    wait(|| f.exited(alerts));

    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(
        p,
        json!({"op":"format_pair","req_id":"pair","code":"cito-abcdefghij","hub_config":config}),
    );
    wait(|| f.frames_for(p, "rpc_result").next().is_some());
    assert_eq!(
        f.frames(p)
            .iter()
            .find(|v| v["op"] == "rpc_result")
            .unwrap()["instruction"],
        "Send \"/start cito-abcdefghij\" to @example_bot"
    );
    let pairing = f.frames_for(p, "rpc_result").next().unwrap();
    assert_eq!(pairing["bot_username"], "example_bot");
    assert_eq!(
        pairing["pairing_url"],
        "https://t.me/example_bot?start=cito-abcdefghij"
    );
    f.send(
        p,
        json!({"op":"configure","hub_config":config,"bindings":[],"cursor":"10"}),
    );
    wait(|| f.frames_for(p, "pair_redeem").next().is_some());
    wait(|| f.frames_for(p, "inbound_reply").next().is_some());
    assert!(f
        .frames(p)
        .iter()
        .filter(|v| v["op"] == "cursor_save")
        .all(|v| v["cursor"].as_str().unwrap().parse::<u64>().unwrap() <= 12));
    f.send(
        p,
        json!({"op":"pair_ack","code":"cito-abcdefghij","ok":true,"owner_user":"alice"}),
    );
    f.send(
        p,
        json!({"op":"reply_ack","update_id":"15","ok":true,"signal_id":"signal-a","error":null}),
    );
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "cursor_save" && v["cursor"] == "16")
    });
    let message = format!(
        "start:{}|first-boundary|{}|second-boundary|{}",
        "😀".repeat(4070),
        "b".repeat(4090),
        "🚀".repeat(850)
    );
    let expected = format!("work\n\n{message}");
    f.send(p,json!({"op":"deliver","delivery_id":"large","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"large"},"signal":{"from":{"title":"work"},"message":message}}));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "delivered" && v["progress"] != true)
    });
    let frame = f
        .frames(p)
        .into_iter()
        .find(|v| v["op"] == "delivered" && v["progress"] != true)
        .unwrap();
    assert_eq!(frame["ok"], true);
    assert_eq!(frame["external_msg_ids"].as_array().unwrap().len(), 4);
    let sent = fs::read_to_string(f.home.join("api-sends.jsonl")).unwrap();
    let chunks = sent
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|v| v["chat_id"] == "large")
        .map(|v| v["text"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 4);
    assert!(chunks
        .iter()
        .all(|text| text.encode_utf16().count() <= 4096));
    assert_eq!(chunks.concat(), expected);
    let outcome = |delivery_id: &str| {
        wait(|| {
            f.frames(p).iter().any(|v| {
                v["delivery_id"] == delivery_id && v["op"] == "delivered" && v["progress"] != true
            })
        });
        f.frames(p)
            .into_iter()
            .find(|v| {
                v["delivery_id"] == delivery_id && v["op"] == "delivered" && v["progress"] != true
            })
            .unwrap()
    };
    for status in [400, 401, 403, 404, 408, 429, 500, 503] {
        let delivery_id = format!("status-{status}");
        f.send(p,json!({"op":"deliver","delivery_id":delivery_id,"claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":format!("status:{status}")},"signal":{"message":"Review"}}));
        let frame = outcome(&delivery_id);
        assert_eq!(frame["ok"], false);
        assert_eq!(
            frame["retryable"],
            matches!(status, 408 | 429) || status >= 500
        );
        assert_eq!(frame["effect_unknown"], false);
        assert_eq!(
            frame["retry_after"],
            if status == 429 { json!(7) } else { Value::Null }
        );
        assert_eq!(
            frame["error"],
            format!("Telegram sendMessage HTTP {status}: Telegram rejected the request")
        );
    }
    let send_calls = || {
        fs::read_to_string(f.home.join("api-methods.jsonl"))
            .unwrap()
            .lines()
            .filter(|line| *line == "\"sendMessage\"")
            .count()
    };
    let before = send_calls();
    // Use the running plugin's NDJSON configure handler, not a direct call to
    // the delivery function with an unchanged in-memory OutboundState.
    f.send(
        p,
        json!({"op":"configure","hub_config":config,"bindings":[],"cursor":"16"}),
    );
    for (delivery_id, chat) in [
        ("cooldown-after-save", "status:429"),
        ("unrelated-after-save", "unrelated"),
    ] {
        f.send(p,json!({"op":"deliver","delivery_id":delivery_id,"claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":chat},"signal":{"message":"Review after save"}}));
    }
    let cooled = outcome("cooldown-after-save");
    assert_eq!(cooled["ok"], false);
    assert_eq!(cooled["retryable"], true);
    assert!(
        cooled["retry_after"]
            .as_u64()
            .is_some_and(|delay| (1..=7).contains(&delay)),
        "{cooled}"
    );
    assert_eq!(outcome("unrelated-after-save")["ok"], true);
    assert_eq!(
        send_calls(),
        before + 1,
        "Only the unrelated destination may hit Telegram"
    );
    f.send(p,json!({"op":"deliver","delivery_id":"uncertain","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"uncertain"},"signal":{"message":"Review"}}));
    let frame = outcome("uncertain");
    assert_eq!(frame["effect_unknown"], true);
    assert_eq!(frame["retryable"], false);
    let message = format!(
        "start:{}|first-boundary|{}|second-boundary|end",
        "a".repeat(4070),
        "b".repeat(4800)
    );
    let expected = format!("Sender\n\n{message}");
    f.send(p,json!({"op":"deliver","delivery_id":"partial","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"partial"},"signal":{"signal_id":"multipart","message":message}}));
    let partial = outcome("partial");
    assert_eq!(partial["ok"], false);
    assert_eq!(partial["retryable"], true);
    assert_eq!(partial["effect_unknown"], false);
    assert_eq!(partial["external_msg_ids"].as_array().unwrap().len(), 1);
    f.send(p,json!({"op":"deliver","delivery_id":"resumed","claim_until_ms":cito_native::plugins::now_ms()+60_000,"retry_safe":true,"already_sent_ids":partial["external_msg_ids"],"config":{"chatId":"partial"},"signal":{"signal_id":"multipart","message":message}}));
    let resumed = outcome("resumed");
    assert_eq!(resumed["ok"], true);
    assert_eq!(resumed["external_msg_ids"].as_array().unwrap().len(), 3);
    assert_eq!(
        resumed["external_msg_ids"][0],
        partial["external_msg_ids"][0]
    );
    let sent = fs::read_to_string(f.home.join("api-sends.jsonl")).unwrap();
    let chunks = sent
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|v| v["chat_id"] == "partial")
        .map(|v| v["text"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks.concat(), expected);
    assert_eq!(
        chunks[1..].concat(),
        expected
            .chars()
            .skip(4096 - "Cito · ".encode_utf16().count())
            .collect::<String>()
    );
    f.eof(p);
    wait(|| f.exited(p));
}

#[test]
fn cached_pid_identity_requires_same_live_invocation_and_plugin_process_command() {
    let _discovery = discovery_serial();
    for (id, bin, entry) in [
        (
            "pi",
            PI,
            "node_modules/@example/pi-coding-agent/dist/cli.js",
        ),
        ("codex", CODEX, "node_modules/@example/codex/bin/codex.js"),
        ("claude", CLAUDE, "node_modules/@example/claude-code/cli.js"),
    ] {
        let f = Fixture::new(json!({}));
        let path = f.dir.join(entry);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, include_str!("../endpoint.cjs")).unwrap();
        let p = f.spawn(
            "node",
            &[path.to_str().unwrap()],
            &[("FIXTURE_HARNESS", id)],
        );
        wait(|| f.frames_for(p, "ready").next().is_some());
        let endpoint = f.pid(p);
        if id == "codex" {
            let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite"))
                .unwrap();
            db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,updated_at INTEGER);INSERT INTO threads VALUES('session-a','/repo',0,1)",&[]).unwrap();
        }
        let mut request = json!({"op":"resolve_caller","endpoint_pid":endpoint,"cwd":"/repo","require_open":true});
        if id == "codex" {
            start_live_codex(&f, "session-a");
            request["_stdio"] = json!({"endpoint_pid":request["endpoint_pid"]});
            request.as_object_mut().unwrap().remove("endpoint_pid");
            request["meta"] = json!({"threadId":"session-a"});
        }
        let resolved = f.plugin(bin, request.clone());
        assert_eq!(resolved["ok"], true, "{resolved}");
        let cached = resolved["caller"].clone();
        assert!(cached["process_identity"]["command"]
            .as_str()
            .unwrap()
            .contains(path.to_str().unwrap()));
        f.send(p, json!({"op":"offline"}));
        wait(|| f.frames_for(p, "offline").next().is_some());
        if id == "codex" {
            fs::remove_file(f.home.join(".codex/state_5.sqlite")).unwrap();
        }
        request["require_open"] = json!(false);
        request["cached_caller"] = cached.clone();
        request["meta"] = json!({"expected_harness":id,"expected_session_id":"session-a"});
        let offline = f.plugin(bin, request.clone());
        if id == "pi" {
            assert_eq!(offline["error_code"], "PI_BRIDGE_UNAVAILABLE");
        } else {
            assert_eq!(offline["caller"], cached);
        }
        for key in ["command", "started_at"] {
            let mut stale = request.clone();
            stale["cached_caller"]["process_identity"][key] = json!("another invocation");
            assert_eq!(f.plugin(bin, stale)["error_code"], "BINDING_REQUIRED");
        }
        let mut wrong = request.clone();
        wrong["meta"]["expected_session_id"] = json!("other");
        assert_eq!(f.plugin(bin, wrong)["error_code"], "INVALID_INPUT");
        f.stop(p);
        assert_eq!(f.plugin(bin, request)["error_code"], "BINDING_REQUIRED");
    }
}
