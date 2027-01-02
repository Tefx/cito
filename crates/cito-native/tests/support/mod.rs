use cito_native::{
    database::Database,
    plugins::{read_loopback_secret, LOOPBACK_AUTH_HEADER},
    support::wait_child_exit,
};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};

pub const NATIVE: &str = env!("CARGO_BIN_EXE_cito-native");
pub const PI: &str = env!("CARGO_BIN_EXE_cito-plugin-pi");
pub const CODEX: &str = env!("CARGO_BIN_EXE_cito-plugin-codex");
pub const CLAUDE: &str = env!("CARGO_BIN_EXE_cito-plugin-claude");
pub const HOOK: &str = env!("CARGO_BIN_EXE_cito-claude-hook");
pub const TELEGRAM: &str = env!("CARGO_BIN_EXE_cito-plugin-telegram");
pub const HUMAN: &str = "{\"expected_harness\":\"human\",\"expected_session_id\":\"default\"}";
static NEXT: AtomicU64 = AtomicU64::new(0);

// Discovery fixtures share this libtest process as their ancestry boundary.
pub fn discovery_serial() -> MutexGuard<'static, ()> {
    static DISCOVERY: Mutex<()> = Mutex::new(());
    DISCOVERY.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(target_os = "macos")]
pub fn desktop_serial() -> MutexGuard<'static, ()> {
    static DESKTOP: Mutex<()> = Mutex::new(());
    DESKTOP.lock().unwrap_or_else(|p| p.into_inner())
}

// Nextest uses a separate process and may also use a different fixture TMPDIR.
// Acquire after desktop_serial and before constructing the fixture.
#[cfg(target_os = "macos")]
pub fn desktop_process_lock() -> cito_native::support::FileLock {
    // SAFETY: geteuid only reads the effective user ID of the test process.
    let uid = unsafe { libc::geteuid() };
    cito_native::support::FileLock::acquire(Path::new(&format!(
        "/tmp/cito-native-test-desktop-{uid}.lock"
    )))
    .expect("Cannot acquire the cross-process desktop test lock")
}
#[cfg(target_os = "linux")]
pub fn login_unit(config_home: &Path) -> [PathBuf; 2] {
    let units = config_home.join("systemd/user");
    let mut services = fs::read_dir(&units)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "service"));
    let unit = services.next().expect("Missing login unit");
    assert!(services.next().is_none(), "Duplicate login units");
    let link = units
        .join("default.target.wants")
        .join(unit.file_name().unwrap());
    assert_eq!(link.canonicalize().unwrap(), unit);
    [unit, link]
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
pub fn port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
#[track_caller]
pub fn wait(predicate: impl FnMut() -> bool) {
    wait_for(Duration::from_secs(20), predicate);
}
#[track_caller]
pub(crate) fn wait_for(timeout: Duration, mut predicate: impl FnMut() -> bool) {
    let until = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        assert!(Instant::now() < until, "condition timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[track_caller]
pub fn read_json(path: impl AsRef<Path>) -> Value {
    let path = path.as_ref();
    let contents = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_slice(&contents).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}
pub fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
pub struct MockRequest {
    pub line: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

// One Content-Length-framed request per connection. Consume the body even on
// rejection: closing with unread request bytes can reset a loopback response.
pub fn read_mock_request(stream: &TcpStream) -> io::Result<MockRequest> {
    const LIMIT: usize = 64 * 1024;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid fixture HTTP request");
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(stream);
    let mut lines = reader.by_ref().take(LIMIT as u64).lines();
    let line = lines
        .next()
        .transpose()?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "No fixture HTTP request"))?;
    let mut headers = BTreeMap::new();
    loop {
        let header = lines.next().ok_or_else(invalid)??;
        if header.is_empty() {
            break;
        }
        let (key, val) = header.split_once(':').ok_or_else(invalid)?;
        headers.insert(key.to_ascii_lowercase(), val.trim().to_owned());
    }
    let length: usize = headers
        .get("content-length")
        .map_or(Ok(0), |s| s.parse())
        .map_err(|_| invalid())?;
    if length > LIMIT || headers.contains_key("transfer-encoding") {
        return Err(invalid());
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(MockRequest {
        line,
        headers,
        body,
    })
}

pub fn reply_mock_http(
    stream: &mut TcpStream,
    status: &str,
    mime: &str,
    body: &[u8],
) -> io::Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(body)?;
    stream.flush()?;
    match stream.shutdown(std::net::Shutdown::Write) {
        // A client may read the entire framed reply and close before shutdown.
        Err(error) if error.kind() == io::ErrorKind::NotConnected => Ok(()),
        result => result,
    }
}

pub fn http(port: u16, path: &str, body: Option<&Value>) -> (u16, Value) {
    try_http(port, path, body).unwrap_or_else(|error| panic!("{error}"))
}

pub fn try_http(port: u16, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let request = http_request(&url, if body.is_some() { "POST" } else { "GET" });
    read_http(request, body)
}

fn http_request(url: &str, method: &str) -> ureq::Request {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .redirects(0)
        .build()
        .request(method, url)
}

fn read_http(request: ureq::Request, body: Option<&Value>) -> Result<(u16, Value), String> {
    let url = request.url().to_owned();
    let result = match body {
        Some(v) => request.send_json(v),
        None => request.call(),
    };
    let response = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Err(format!("{url}: {e}")),
    };
    let status = response.status();
    let text = response
        .into_string()
        .map_err(|error| format!("{url}: {error}"))?;
    let value = serde_json::from_str(&text)
        .or_else(|_| {
            serde_json::from_str(
                text.lines()
                    .find_map(|l| l.strip_prefix("data:"))
                    .unwrap_or(""),
            )
        })
        .map_err(|_| format!("{url}: {text}"))?;
    Ok((status, value))
}
/// An owned, profile-scoped client that can move into a concurrent request thread.
pub struct DaemonClient {
    port: u16,
    state: PathBuf,
}

impl DaemonClient {
    pub fn secret(&self) -> String {
        read_loopback_secret(&self.state)
            .expect("Read daemon loopback secret")
            .expect("Daemon did not publish a loopback secret")
    }

    pub fn post(&self, path: &str) -> ureq::Request {
        http_request(&format!("http://127.0.0.1:{}{path}", self.port), "POST")
            .set(LOOPBACK_AUTH_HEADER, &self.secret())
    }

    #[track_caller]
    pub fn http(&self, path: &str, body: &Value) -> (u16, Value) {
        read_http(self.post(path), Some(body)).unwrap_or_else(|error| panic!("{error}"))
    }
}

// Keep endpoint PIDs stable while giving their stdin a real terminal vnode.
pub fn spawn_interactive(f: &Fixture, bin: &str, args: &[&str], extra: &[(&str, &str)]) -> usize {
    let mut command = vec!["-c", "import os,sys; m,s=os.openpty(); os.dup2(s,0); os.set_inheritable(m,True); os.close(s); os.execvp(sys.argv[1],sys.argv[1:])", bin];
    command.extend_from_slice(args);
    f.spawn("python3", &command, extra)
}

pub fn start_live_codex(f: &Fixture, session: &str) -> u32 {
    let cli = f.dir.join("codex.js");
    fs::write(
        &cli,
        "console.log(JSON.stringify({op:'ready'})); setInterval(()=>{},1000);",
    )
    .unwrap();
    let process = spawn_interactive(f, "node", &[cli.to_str().unwrap(), "resume", session], &[]);
    wait(|| f.frames_for(process, "ready").next().is_some());
    f.pid(process)
}

pub fn ui_frames(f: &Fixture) -> Vec<Value> {
    fs::read_to_string(f.home.join("ui-frames"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
pub fn install_builtin_override(f: &Fixture, id: &str, manifest: Value) -> PathBuf {
    let path = f.state.join("plugins").join(id);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("plugin.json"), manifest.to_string()).unwrap();
    path
}
pub fn install_provider_command(f: &Fixture, id: &str, command: Value) -> PathBuf {
    let mut manifest: Value = serde_json::from_slice(
        &fs::read(root().join("plugins").join(id).join("plugin.json")).unwrap(),
    )
    .unwrap();
    manifest["command"] = command;
    install_builtin_override(f, id, manifest)
}
pub fn channel_provider(f: &Fixture, id: &str, fields: Value) -> PathBuf {
    install_builtin_override(
        f,
        id,
        json!({"id":id,"kind":"human-channel","scope":"hub","displayName":"Fixture Channel",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"fields":fields}),
    )
}

struct Process {
    child: Child,
    stopped: Option<Result<ExitStatus, String>>,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}
impl Process {
    fn stop(&mut self) -> Result<ExitStatus, String> {
        if let Some(result) = &self.stopped {
            return result.clone();
        }
        let mut errors = Vec::new();
        let signal_group = |signal| {
            // SAFETY: process_group(0) gives the child its own group. Only wait() below
            // releases its PID, so even an already-exited leader still reserves the ID.
            if unsafe { libc::kill(-(self.child.id() as i32), signal) } < 0 {
                let error = std::io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ESRCH) => {}
                    // macOS can return EPERM when only the zombie leader remains.
                    Some(libc::EPERM)
                        if wait_child_exit(&self.child, Duration::ZERO) == Ok(true) => {}
                    _ => return Err(format!("Cannot signal child group: {error}")),
                }
            }
            Ok(())
        };
        let graceful = wait_child_exit(&self.child, Duration::ZERO).and_then(|exited| {
            if !exited {
                signal_group(libc::SIGTERM)?;
                wait_child_exit(&self.child, Duration::from_secs(2))?;
            }
            Ok(())
        });
        errors.extend(graceful.err());
        errors.extend(signal_group(libc::SIGKILL).err());
        let status = self
            .child
            .wait()
            .map_err(|e| format!("Cannot reap child: {e}"));

        let until = Instant::now() + Duration::from_secs(2);
        for reader in self.readers.drain(..) {
            while !reader.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if !reader.is_finished() {
                errors.push("Process output reader timed out".into());
            } else if reader.join().is_err() {
                errors.push("Process output reader panicked".into());
            }
        }
        let result = if errors.is_empty() {
            status
        } else {
            errors.extend(status.err());
            Err(errors.join("; "))
        };
        self.stopped = Some(result.clone());
        result
    }
}
pub struct Fixture {
    pub dir: PathBuf,
    pub state: PathBuf,
    pub home: PathBuf,
    pub config: PathBuf,
    pub port: u16,
    pub env: BTreeMap<String, String>,
    children: RefCell<Vec<Process>>,
}
impl Fixture {
    pub fn new(config: Value) -> Self {
        Self::with_state(config, port(), "state")
    }
    pub fn new_dedicated(config: Value) -> Self {
        Self::with_state(config, port(), "home/.cito")
    }
    pub fn new_with_endpoint(config: Value) -> (Self, TcpListener) {
        let endpoint = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = endpoint.local_addr().unwrap().port();
        (Self::with_state(config, port, "state"), endpoint)
    }
    fn with_state(config: Value, port: u16, state_relative: &str) -> Self {
        let scratch = ["CITO_TEST_SCRATCH_DIR", "TMPDIR"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|path| !path.is_empty())
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        let dir = std::path::absolute(scratch).unwrap().join(format!(
            "ct-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let home = dir.join("home");
        let state = dir.join(state_relative);
        let path = state.join("config.json");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::write(&path, config.to_string()).unwrap();
        let mock = dir.join("mock");
        script(
            &mock,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/mock-calls\"\n",
        );
        let mut env = BTreeMap::new();
        for (k, v) in [
            ("HOME", home.display().to_string()),
            ("CITO_STATE_DIR", state.display().to_string()),
            ("CITO_CONFIG_PATH", path.display().to_string()),
            ("CITO_DAEMON_PORT", port.to_string()),
            ("PATH", std::env::var("PATH").unwrap()),
            ("TMPDIR", dir.display().to_string()),
            ("USER", "alice".into()),
            ("CITO_USER", "alice".into()),
            ("CITO_HOST_NAME", "mac-studio".into()),
            (
                "CITO_PROCESS_DISCOVERY_ROOT_PID",
                std::process::id().to_string(),
            ),
            ("CITO_PI_PROCESS_DISCOVERY", "0".into()),
            ("CITO_PI_ALLOW_HEADLESS_DISCOVERY", "1".into()),
            ("CITO_DISABLE_UI", "1".into()),
            ("CITO_UI_HEADLESS", "1".into()),
            // Child executables are debug builds, not cfg(test). Their mock
            // OIDC issuers bind to 127.0.0.1 with ephemeral ports.
            ("CITO_ALLOW_HTTP_OIDC_LOOPBACK", "1".into()),
            (
                "CITO_BUILTIN_PLUGINS_DIR",
                root().join("plugins").display().to_string(),
            ),
        ] {
            env.insert(k.into(), v);
        }
        // Populate the sandbox environment once, including for shebangs, exec
        // wrappers and runtime processes launched indirectly by the daemon.
        let watchdog = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/watchdog");
        let python_path = std::env::join_paths(
            std::iter::once(watchdog.clone()).chain(
                env.get("PYTHONPATH")
                    .into_iter()
                    .flat_map(std::env::split_paths),
            ),
        )
        .unwrap();
        env.insert("PYTHONPATH".into(), python_path.into_string().unwrap());
        env.insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
        let node_preload = watchdog.join("owner-watchdog.cjs");
        let node_preload = node_preload
            .to_str()
            .unwrap()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        env.insert(
            "NODE_OPTIONS".into(),
            format!("--require=\"{node_preload}\""),
        );
        env.insert("CITO_TEST_OWNER_PID".into(), std::process::id().to_string());
        env.insert("CITO_TEST_OIDC_LOCK_DIR".into(), dir.display().to_string());
        for key in ["CITO_OPEN_BIN", "CITO_BROWSER_BIN"] {
            env.insert(key.into(), mock.display().to_string());
        }
        Self {
            dir,
            state,
            home,
            config: path,
            port,
            env,
            children: RefCell::new(Vec::new()),
        }
    }
    pub fn spawn(&self, bin: &str, args: &[&str], extra: &[(&str, &str)]) -> usize {
        let mut command = self.command_builder(bin, args);
        command.envs(extra.iter().copied()).stdin(Stdio::piped());
        let mut child = command.spawn().unwrap_or_else(|e| panic!("{bin}: {e}"));
        let stdout = Arc::new(Mutex::new(String::new()));
        let stderr = Arc::new(Mutex::new(String::new()));
        let mut readers = Vec::new();
        for (input, output) in [
            (
                Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
                stdout.clone(),
            ),
            (
                Box::new(child.stderr.take().unwrap()) as Box<dyn std::io::Read + Send>,
                stderr.clone(),
            ),
        ] {
            readers.push(std::thread::spawn(move || {
                for line in BufReader::new(input).lines().map_while(Result::ok) {
                    let mut text = output.lock().unwrap();
                    text.push_str(&line);
                    text.push('\n');
                }
            }));
        }
        let mut children = self.children.borrow_mut();
        let index = children.len();
        children.push(Process {
            child,
            stopped: None,
            stdout,
            stderr,
            readers,
        });
        index
    }
    pub fn command_builder(&self, bin: &str, args: &[&str]) -> Command {
        let mut command = Command::new(bin);
        command
            .args(args)
            .env_clear()
            .envs(&self.env)
            .current_dir(&self.dir)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    pub fn send_raw(&self, index: usize, bytes: &[u8]) {
        let mut children = self.children.borrow_mut();
        let input = children[index].child.stdin.as_mut().unwrap();
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
    }
    pub fn send(&self, index: usize, value: Value) {
        self.send_raw(index, format!("{value}\n").as_bytes());
    }
    pub fn output(&self, index: usize, error: bool) -> String {
        self.with_output(index, error, str::to_owned)
    }
    pub fn with_output<T>(&self, index: usize, error: bool, read: impl FnOnce(&str) -> T) -> T {
        let children = self.children.borrow();
        let p = &children[index];
        let value = if error { &p.stderr } else { &p.stdout };
        let text = value.lock().unwrap();
        read(&text)
    }
    pub fn frames(&self, index: usize) -> Vec<Value> {
        self.output(index, false)
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
    pub fn frames_for<'a>(
        &self,
        index: usize,
        op: &'a str,
    ) -> impl DoubleEndedIterator<Item = Value> + 'a {
        self.frames(index)
            .into_iter()
            .filter(move |frame| frame["op"] == op)
    }
    pub fn eof(&self, index: usize) {
        self.children.borrow_mut()[index].child.stdin.take();
    }
    pub fn pid(&self, index: usize) -> u32 {
        self.children.borrow()[index].child.id()
    }
    pub fn signal(&self, index: usize, signal: i32) {
        let children = self.children.borrow();
        let p = &children[index];
        if p.stopped.is_none() {
            // SAFETY: the fixture still owns this unreaped PID.
            unsafe { libc::kill(p.child.id() as i32, signal) };
        }
    }
    pub fn exited(&self, index: usize) -> bool {
        let children = self.children.borrow();
        let p = &children[index];
        match &p.stopped {
            Some(Ok(_)) => true,
            Some(Err(error)) => panic!("Process cleanup failed: {error}"),
            None => wait_child_exit(&p.child, Duration::ZERO).unwrap(),
        }
    }
    pub fn stop(&self, index: usize) {
        self.children.borrow_mut()[index]
            .stop()
            .unwrap_or_else(|error| panic!("Process cleanup failed: {error}"));
    }
    /// Exit notification alone does not guarantee the capture threads saw EOF.
    #[track_caller]
    pub fn wait_for_exit(&self, index: usize, timeout: Duration) -> ExitStatus {
        wait_for(timeout, || self.exited(index));
        self.children.borrow_mut()[index]
            .stop()
            .unwrap_or_else(|error| panic!("Process cleanup failed: {error}"))
    }
    pub fn command(&self, bin: &str, args: &[&str], input: &str) -> (bool, String, String) {
        let i = self.spawn(bin, args, &[]);
        if !input.is_empty() {
            self.send_raw(i, input.as_bytes());
        }
        self.eof(i);
        let success = self.wait_for_exit(i, Duration::from_secs(30)).success();
        (success, self.output(i, false), self.output(i, true))
    }
    pub fn plugin(&self, bin: &str, mut request: Value) -> Value {
        request["state_dir"] = json!(self.state);
        request["env"] = json!(self.env);
        let (ok, out, err) = self.command(bin, &[], &format!("{request}\n"));
        assert!(ok, "{err}");
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}: {err}"))
    }
    pub fn daemon(&self, extra: &[(&str, &str)]) -> usize {
        let index = self.spawn(NATIVE, &["daemon"], extra);
        wait(|| {
            // A preceding CLI command may have started a compatible daemon in
            // this sandbox. Match the state directory, not the launcher PID.
            if try_http(self.port, "/health", None).is_ok_and(|(status, health)| {
                status == 200
                    && health["version"] == env!("CARGO_PKG_VERSION")
                    && health["stateDir"] == json!(self.state)
            }) {
                return true;
            }
            assert!(!self.exited(index), "{}", self.output(index, true));
            false
        });
        index
    }
    pub fn hub(&self) -> (usize, u16) {
        let p = port();
        (self.hub_on(p), p)
    }
    pub fn inventory_proxy(&self, proxy_port: u16, hub_port: u16) {
        let script = root().join("crates/cito-native/tests/support/inventory-proxy.py");
        let proxy = self.spawn(
            "python3",
            &[
                script.to_str().unwrap(),
                &proxy_port.to_string(),
                &hub_port.to_string(),
            ],
            &[],
        );
        wait(|| self.frames_for(proxy, "ready").next().is_some());
    }
    pub fn hub_on(&self, p: u16) -> usize {
        let index = self.spawn(
            NATIVE,
            &[
                "hub",
                "--bind",
                "127.0.0.1",
                "--port",
                &p.to_string(),
                "--data-dir",
                self.state.join("hub").to_str().unwrap(),
                "--auth",
                "none",
            ],
            &[],
        );
        wait(|| {
            assert!(!self.exited(index), "{}", self.output(index, true));
            try_http(p, "/health", None).is_ok_and(|(status, health)| {
                status == 200 && health["version"] == env!("CARGO_PKG_VERSION")
            })
        });
        index
    }
    pub fn daemon_client(&self) -> DaemonClient {
        DaemonClient {
            port: self.port,
            state: self.state.clone(),
        }
    }
    pub fn action(&self, value: Value) -> (u16, Value) {
        self.daemon_client().http("/ui", &value)
    }
    #[track_caller]
    pub fn action_ok(&self, action: Value) -> Value {
        let (status, body) = self.action(action);
        assert_eq!(status, 200, "{body}");
        body
    }
    pub fn snapshot(&self) -> Value {
        self.action_ok(json!({"op":"get_snapshot"}))
    }
    pub fn mcp_response(&self, method: &str, params: Value) -> (u16, Value) {
        self.daemon_client().http(
            "/mcp",
            &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
    }
    #[track_caller]
    pub fn mcp(&self, method: &str, params: Value) -> Value {
        let (s, v) = self.mcp_response(method, params);
        assert_eq!(s, 200, "{v}");
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }
    #[track_caller]
    pub fn assert_invalid_tool(&self, name: &str, args: Value, meta: Value, message: &str) {
        let (status, frame) = self.mcp_response(
            "tools/call",
            json!({"name":name,"arguments":args,"_meta":meta}),
        );
        assert_eq!(status, 200, "{frame}");
        assert_eq!(
            frame,
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":message}})
        );
    }
    pub fn tool_result(&self, name: &str, args: Value, meta: Value) -> Value {
        self.mcp(
            "tools/call",
            json!({"name":name,"arguments":args,"_meta":meta}),
        )
    }
    pub fn tool(&self, name: &str, args: Value, meta: Value) -> Value {
        let v = self.tool_result(name, args, meta);
        assert_ne!(v["isError"], true, "{v}");
        serde_json::from_str(v["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    pub fn db(&self, name: &str) -> Database {
        Database::open(&self.state.join(name)).unwrap()
    }
    pub fn rows(&self, sql: &str) -> Vec<Value> {
        self.db("state.sqlite").query(sql, &[]).unwrap()
    }
    pub fn recording_daemon(&self) -> usize {
        let index = self.daemon(&[
            ("CITO_DISABLE_UI", "0"),
            ("CITO_UI_BINARY", self.recording_ui().to_str().unwrap()),
        ]);
        // The first recorded frame confirms the daemon attached the UI mailbox.
        wait(|| self.home.join("ui-pid").exists() && !ui_frames(self).is_empty());
        index
    }
    pub fn recording_ui(&self) -> PathBuf {
        let path = self.dir.join("ui.py");
        script(&path, "#!/usr/bin/env python3\nimport os,sys\nopen(os.environ['HOME']+'/ui-pid','w').write(str(os.getpid()))\nwith open(os.environ['HOME']+'/ui-frames','a') as out:\n for line in sys.stdin:\n  out.write(line); out.flush()\n");
        path
    }
    pub fn provider(&self, outcome: &str) -> Value {
        let d = install_builtin_override(
            self,
            "fixture",
            json!({"id":"fixture","kind":"agent-harness","displayName":"Fixture","tier":"experimental","command":["python3","./driver.py"]}),
        );
        fs::write(
            d.join("options.json"),
            json!({"session_id":"session-1","status":"alive","outcome":outcome}).to_string(),
        )
        .unwrap();
        fs::write(d.join("driver.py"), include_str!("provider.py")).unwrap();
        json!({"expected_harness":"fixture","expected_session_id":"session-1"})
    }
}
#[test]
#[ignore = "subprocess worker for teardown regression"]
fn fixture_teardown_failure_worker() {
    let mode = std::env::var("CITO_TEARDOWN_CASE").unwrap();
    let fixture = Fixture::new(json!({}));
    fs::write(
        std::env::var("CITO_TEARDOWN_PATH").unwrap(),
        fixture.dir.to_str().unwrap(),
    )
    .unwrap();
    #[cfg(debug_assertions)]
    if mode == "owner-sigkill" {
        let (ok, out, err) = fixture.command(NATIVE, &["status", "--json"], "");
        assert!(ok, "{out}\n{err}");
        let (_, health) = http(fixture.port, "/health", None);
        assert_eq!(health["stateDir"], json!(fixture.state));
        let daemon = u32::try_from(health["pid"].as_u64().unwrap()).unwrap();
        assert_ne!(daemon, std::process::id());
        let python = fixture.spawn(
            "python3",
            &[
                "-c",
                r#"
import socketserver
with socketserver.TCPServer(('127.0.0.1', 0), socketserver.BaseRequestHandler) as server:
    print('ready', flush=True)
    server.serve_forever()
"#,
            ],
            &[],
        );
        let mut pids = vec![daemon, fixture.pid(python)];
        let mut servers = vec![python];
        match fixture.command_builder("node", &["--version"]).output() {
            Ok(output) => {
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let node = fixture.spawn("node", &["-e", "require('net').createServer().listen(0, '127.0.0.1', () => console.log('ready'))"], &[]);
                servers.push(node);
                pids.push(fixture.pid(node));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => panic!("Cannot start Node: {error}"),
        }
        wait(|| {
            servers
                .iter()
                .all(|&server| fixture.output(server, false) == "ready\n")
        });
        for server in servers {
            assert!(fixture.output(server, true).is_empty());
        }
        println!("{}", json!({"op":"ready","pids":pids}));
        // EOF is the fallback cleanup path if the caller cannot reach SIGKILL.
        io::copy(&mut io::stdin(), &mut io::sink()).unwrap();
        return;
    }
    if mode == "command-fast-exit" {
        assert!(fixture.command("/bin/sh", &["-c", "exit 0"], "").0);
        return;
    }
    if mode == "drop-fast-exit" {
        let i = fixture.spawn("/bin/sh", &["-c", "exit 0"], &[]);
        wait(|| fixture.exited(i));
        return;
    }
    if mode.ends_with("-descendant") {
        // The sleep inherits both output pipes. Its PID is recorded outside the
        // worker's sandbox so the caller can check liveness even after a panic.
        let pid_file = std::env::var("CITO_TEARDOWN_PID").unwrap();
        let args = [
            "-c",
            "sleep 30 & echo $! > \"$1\"; echo out; echo err >&2; exit 23",
            "sh",
            &pid_file,
        ];
        if mode == "command-descendant" {
            assert_eq!(
                fixture.command("/bin/sh", &args, ""),
                (false, "out\n".into(), "err\n".into())
            );
            assert!(fixture.exited(0));
            fixture.stop(0);
            return;
        }
        let i = fixture.spawn("/bin/sh", &args, &[]);
        wait(|| fixture.exited(i));
        if mode == "drop-descendant" {
            return;
        }
        // Continue into the failing health probe during primary panic cleanup.
    }
    if matches!(mode.as_str(), "ordinary-reader" | "ordinary-reader-timeout") {
        let i = fixture.spawn("/bin/sh", &["-c", "exit 0"], &[]);
        fixture.children.borrow_mut()[i]
            .readers
            .push(std::thread::spawn(move || {
                if mode == "ordinary-reader" {
                    panic!("fixture reader failed");
                }
                loop {
                    std::thread::park();
                }
            }));
        return;
    }
    let listener = TcpListener::bind(("127.0.0.1", fixture.port)).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            if mode.contains("malformed") && read_mock_request(&stream).is_ok() {
                let _ = reply_mock_http(&mut stream, "200 OK", "application/json", b"invalid");
            }
            // Closing immediately also covers a successful TCP preflight followed by EOF.
        }
    });
    if std::env::var("CITO_TEARDOWN_CASE")
        .unwrap()
        .starts_with("panic")
    {
        panic!("primary assertion failure");
    }
    drop(fixture);
}

#[test]
fn fixture_teardown_settles_children_and_preserves_primary_failures() {
    use std::os::unix::process::ExitStatusExt;
    let parent = Fixture::new(json!({}));
    let marker = parent.dir.join("child-directory");
    for mode in [
        "panic-closed",
        "panic-malformed",
        "ordinary-closed",
        "ordinary-malformed",
        "ordinary-reader",
        "ordinary-reader-timeout",
        "command-fast-exit",
        "drop-fast-exit",
        "command-descendant",
        "drop-descendant",
        "panic-descendant",
    ] {
        let pid_file = parent.dir.join(format!("{mode}.pid"));
        let mut command = parent.command_builder(
            std::env::current_exe().unwrap().to_str().unwrap(),
            &[
                "--exact",
                "support::fixture_teardown_failure_worker",
                "--ignored",
                "--nocapture",
            ],
        );
        command
            .env("CITO_TEARDOWN_CASE", mode)
            .env("CITO_TEARDOWN_PATH", &marker)
            .env("CITO_TEARDOWN_PID", &pid_file);
        let output =
            cito_native::support::run_command_with_timeout(command, Duration::from_secs(8))
                .unwrap()
                .unwrap_or_else(|| panic!("{mode}: teardown timed out"));
        assert_eq!(output.status.signal(), None, "{mode}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if mode.starts_with("command-") || mode.starts_with("drop-") {
            assert!(output.status.success(), "{mode}: {output:?}");
        } else {
            assert_eq!(output.status.code(), Some(101), "{mode}: {output:?}");
            assert!(
                stderr.contains(if mode.starts_with("panic") {
                    "primary assertion failure"
                } else {
                    "Fixture teardown failed"
                }),
                "{mode}: {stderr}"
            );
        }
        if mode.ends_with("-descendant") {
            let pid = fs::read_to_string(pid_file)
                .unwrap()
                .trim()
                .parse::<u32>()
                .unwrap();
            assert!(pid > 1);
            wait(|| !cito_native::support::alive(pid));
        }
        if mode == "ordinary-reader-timeout" {
            assert!(
                stderr.contains("Process output reader timed out"),
                "{stderr}"
            );
        }
        if mode == "ordinary-reader" {
            assert!(
                stderr.contains("Process output reader panicked"),
                "{stderr}"
            );
        }
        let child_dir = fs::read_to_string(&marker).unwrap();
        fs::remove_file(&marker).unwrap();
        assert!(
            !Path::new(&child_dir).exists(),
            "Fixture directory survived: {child_dir}"
        );
    }
}

#[cfg(debug_assertions)]
#[test]
fn fixture_teardown_children_self_exit_after_owner_sigkill() {
    use cito_native::support::{alive, process_instance_matches, process_start};
    use std::os::unix::process::ExitStatusExt;

    let fixture = Fixture::new(json!({}));
    let marker = fixture.dir.join("child-directory");
    let owner = fixture.spawn(
        std::env::current_exe().unwrap().to_str().unwrap(),
        &[
            "--exact",
            "support::fixture_teardown_failure_worker",
            "--ignored",
            "--nocapture",
        ],
        &[
            ("CITO_TEARDOWN_CASE", "owner-sigkill"),
            ("CITO_TEARDOWN_PATH", marker.to_str().unwrap()),
        ],
    );
    let startup = Instant::now() + Duration::from_secs(10);
    let ready = loop {
        if let Some(frame) = fixture.frames_for(owner, "ready").next() {
            break frame;
        }
        if fixture.exited(owner) || Instant::now() >= startup {
            fixture.eof(owner);
            fixture.wait_for_exit(owner, Duration::from_secs(25));
            panic!("Owner startup failed: {}", fixture.output(owner, true));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let children: Vec<_> = ready["pids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            let pid = u32::try_from(value.as_u64().unwrap()).unwrap();
            (
                pid,
                process_start(pid).expect("Child must be live when owner is killed"),
            )
        })
        .collect();
    // Keep the state directory in place until the liveness assertion has
    // been made; otherwise the daemon could pass via the state-dir fallback.
    fixture.signal(owner, libc::SIGKILL);
    assert_eq!(
        fixture
            .wait_for_exit(owner, Duration::from_secs(2))
            .signal(),
        Some(libc::SIGKILL)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while children.iter().any(|(pid, _)| alive(*pid)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut survivors = Vec::new();
    for (pid, start) in children {
        if process_instance_matches(pid, &start) {
            survivors.push(pid);
            // SAFETY: only signal a verified invocation from the test worker.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
    assert!(
        survivors.is_empty(),
        "Children survived their owner: {survivors:?}"
    );
}

#[test]
fn fixture_teardown_escalates_for_a_detached_daemon_that_ignores_term() {
    use std::os::unix::process::ExitStatusExt;
    let fixture = Fixture::new(json!({}));
    let command = r#"
import http.server, json, os, signal, socketserver, sys
signal.signal(signal.SIGTERM, signal.SIG_IGN)
signal.alarm(12)
class Health(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        assert self.path == '/health'
        body = json.dumps({'ok': True, 'pid': os.getpid(), 'stateDir': sys.argv[2]}).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
socketserver.TCPServer(('127.0.0.1', int(sys.argv[1])), Health).serve_forever()
"#;
    // This daemon is intentionally not registered with Fixture::children.
    let mut child = fixture
        .command_builder(
            "python3",
            &[
                "-c",
                command,
                &fixture.port.to_string(),
                fixture.state.to_str().unwrap(),
            ],
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let reaper = std::thread::spawn(move || child.wait().unwrap());
    wait_for(Duration::from_secs(2), || {
        TcpStream::connect(("127.0.0.1", fixture.port)).is_ok()
            && try_http(fixture.port, "/health", None).is_ok_and(|(_, health)| health["pid"] == pid)
    });
    let started = Instant::now();
    drop(fixture);
    assert!(started.elapsed() >= Duration::from_secs(3));
    assert_eq!(reaper.join().unwrap().signal(), Some(libc::SIGKILL));
    assert!(!cito_native::support::alive(pid));
}

/// The display name changes on refresh; the verified subject does not.
pub fn renewable_oidc_issuer(f: &Fixture) -> String {
    let keys = root().join("crates/cito-native/tests/hub/fixtures");
    let provider = f.spawn("python3", &["-u", "-c", r#"import base64,http.server,json,pathlib,socketserver,subprocess,sys,time,urllib.parse as url
keys=pathlib.Path(sys.argv[1])
def b64(raw): return base64.urlsafe_b64encode(raw).rstrip(b'=')
def part(obj): return b64(json.dumps(obj).encode())
class Provider(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def reply(self,obj):
  raw=json.dumps(obj).encode(); self.send_response(200); self.send_header('Content-Length',str(len(raw))); self.end_headers(); self.wfile.write(raw)
 def do_GET(self):
  if self.path=='/jwks':
   n=bytes.fromhex((keys/'rsa-modulus.txt').read_text().strip().split('=')[1]); self.reply({'keys':[{'kty':'RSA','kid':'fixture','alg':'RS256','n':b64(n).decode(),'e':'AQAB'}]})
  else: self.reply({'issuer':issuer,'authorization_endpoint':issuer+'/authorize','token_endpoint':issuer+'/token','jwks_uri':issuer+'/jwks'})
 def do_POST(self):
  p=url.parse_qs(self.rfile.read(int(self.headers['Content-Length'])).decode()); now=int(time.time()); claims={'iss':issuer,'sub':'shared','aud':p['client_id'][0],'iat':now,'exp':now+600,'preferred_username':'renamed' if 'refresh_token' in p else 'alice'}
  if 'code' in p: claims['nonce']=p['code'][0]
  payload=part({'alg':'RS256','kid':'fixture'})+b'.'+part(claims); signature=subprocess.check_output(['openssl','dgst','-sha256','-sign',keys/'rsa-private.pem'],input=payload)
  self.reply({'id_token':(payload+b'.'+b64(signature)).decode(),'refresh_token':'renewable'})
s=socketserver.ThreadingTCPServer(('127.0.0.1',0),Provider); issuer='http://127.0.0.1:'+str(s.server_address[1]); print(json.dumps(issuer),flush=True); s.serve_forever()
"#, keys.to_str().unwrap()], &[]);
    wait(|| !f.frames(provider).is_empty());
    f.frames(provider)[0].as_str().unwrap().to_owned()
}

pub fn spawn_oidc_role_denied_provider(f: &Fixture, gate_second_exchange: bool) -> (usize, String) {
    let keys = root().join("crates/cito-native/tests/hub/fixtures");
    let gate_flag = if gate_second_exchange { "1" } else { "0" };
    let provider = f.spawn(
        "python3",
        &[
            "-u",
            "-c",
            r#"
import base64, http.server, json, pathlib, socketserver, subprocess, sys, threading, time, urllib.parse
keys = pathlib.Path(sys.argv[1])
gate_second = sys.argv[2] == "1"
release = threading.Event()
exchanges = 0
def b64(raw): return base64.urlsafe_b64encode(raw).rstrip(b'=')
class Provider(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, body, status=200):
        raw = json.dumps(body).encode()
        self.send_response(status); self.send_header('Content-Length', str(len(raw))); self.end_headers()
        self.wfile.write(raw)
    def auth_or_deny(self):
        if self.headers.get('Authorization'):
            self.reply({'ok':False, 'error':{'code':'FORBIDDEN','message':'Account lacks required OIDC role'}}, 403)
            print(json.dumps('denied'), flush=True)
        else:
            self.reply({'ok':False, 'error':{'code':'UNAUTHORIZED','message':'Missing bearer token'}}, 401)
    def do_GET(self):
        if self.path == '/v1/events': return self.auth_or_deny()
        if self.path == '/release':
            release.set()
            return self.reply({})
        if self.path == '/jwks':
            modulus = bytes.fromhex((keys/'rsa-modulus.txt').read_text().strip().split('=')[1])
            return self.reply({'keys':[{'kty':'RSA','kid':'fixture','alg':'RS256','n':b64(modulus).decode(),'e':'AQAB'}]})
        self.reply({'issuer':issuer,'authorization_endpoint':issuer+'/authorize','token_endpoint':issuer+'/token','jwks_uri':issuer+'/jwks'})
    def do_POST(self):
        raw = self.rfile.read(int(self.headers['Content-Length']))
        if self.path == '/v1/rpc': return self.auth_or_deny()
        global exchanges
        exchanges += 1
        if gate_second and exchanges == 2:
            print(json.dumps('exchanging'), flush=True)
            if not release.wait(5): return self.reply({}, 503)
        form = urllib.parse.parse_qs(raw.decode())
        now = int(time.time())
        claims = dict(iss=issuer, sub='alice', aud='client', iat=now, exp=now+600, nonce=form['code'][0])
        payload = b64(b'{"alg":"RS256","kid":"fixture"}') + b'.' + b64(json.dumps(claims).encode())
        signature = subprocess.check_output(['openssl','dgst','-sha256','-sign',keys/'rsa-private.pem'], input=payload)
        self.reply({'id_token':(payload+b'.'+b64(signature)).decode()})
# HTTPServer.server_bind does a reverse DNS lookup even for loopback.
server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Provider)
issuer = 'http://127.0.0.1:' + str(server.server_address[1])
print(json.dumps(issuer), flush=True)
server.serve_forever()
"#,
            keys.to_str().unwrap(),
            gate_flag,
        ],
        &[],
    );
    wait(|| !f.frames(provider).is_empty());
    let issuer = f.frames(provider).remove(0).as_str().unwrap().to_owned();
    (provider, issuer)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let mut failures = Vec::new();
        for p in self.children.get_mut().iter_mut().rev() {
            failures.extend(p.stop().err());
        }
        // CLI auto-starts a detached daemon. Only stop a health-verified sandbox owner.
        if TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
            let health = try_http(self.port, "/health", None);
            if let Err(error) = &health {
                failures.push(error.clone());
            }
            let h = health.map(|(_, value)| value).unwrap_or(Value::Null);
            if h["stateDir"] == json!(self.state) {
                if let Some(pid) = h["pid"]
                    .as_u64()
                    .and_then(|pid| i32::try_from(pid).ok())
                    .filter(|&pid| pid > 1)
                {
                    use cito_native::support::{alive, process_start};
                    let started = process_start(pid as u32);
                    let same_owner = || started.is_some() && process_start(pid as u32) == started;
                    if started.is_none() && alive(pid as u32) {
                        failures.push(format!("Cannot verify detached daemon PID {pid}"));
                    }
                    for signal in [libc::SIGTERM, libc::SIGKILL] {
                        if !same_owner() {
                            break;
                        }
                        // The health response names our sandbox; the start time
                        // also prevents targeting a reused PID on escalation.
                        unsafe { libc::kill(pid, signal) };
                        let until = Instant::now() + Duration::from_secs(3);
                        while same_owner() && Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    if same_owner() {
                        failures.push(format!(
                            "Detached daemon PID {pid} did not stop after SIGKILL"
                        ));
                    }
                }
            }
        }
        let removed = fs::remove_dir_all(&self.dir);
        assert!(
            std::thread::panicking() || (removed.is_ok() && failures.is_empty()),
            "Fixture teardown failed: errors={failures:?}, removal={removed:?}"
        );
    }
}
