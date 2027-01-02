use super::*;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        // The full cancellation socket pathname must fit Darwin's sun_path.
        let path =
            Path::new("/tmp").join(format!("cito-login-{}", crate::support::random_uuid_v4()));
        assert!(path.join("cancel.sock").as_os_str().len() < 104);
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[derive(Default)]
struct ProviderState {
    refresh_requests: usize,
    required_refresh_token: Option<&'static str>,
    authorization_requests: usize,
    code_requests: usize,
    refresh_status: u16,
    refresh_error: Option<&'static str>,
    reject_code: bool,
    jwks_unavailable: bool,
    subject: String,
    refresh_token: Option<&'static str>,
    bad_signature: bool,
    bad_nonce: bool,
    omit_nonce: bool,
    expires_in: i64,
    authorization_query: String,
    omit_authorization_endpoint: bool,
    scopes_supported: Option<Vec<String>>,
    requested_scopes: String,
    requested_prompts: Vec<String>,
    challenge: String,
    redirect: String,
    nonce: String,
    stall: String,
    stall_reached: Option<std::sync::mpsc::Sender<()>>,
    jwks_served: Option<std::sync::mpsc::Sender<()>>,
    token_gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
}
pub(in crate::core) struct Provider {
    issuer: String,
    state: Arc<Mutex<ProviderState>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
fn sign(
    issuer: &str,
    sub: &str,
    nonce: Option<&str>,
    expires_in: i64,
    bad_signature: bool,
) -> String {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("login-key".into());
    let now = crate::plugins::now_ms() / 1000;
    let mut claims = json!({"iss":issuer,"aud":"client","sub":sub,"preferred_username":"Alice","iat":now,"exp":now.saturating_add_signed(expires_in)});
    if let Some(nonce) = nonce {
        claims["nonce"] = json!(nonce);
    }
    let key = EncodingKey::from_ec_pem(include_bytes!("fixtures/ec-private.pem")).unwrap();
    let token = encode(&header, &claims, &key).unwrap();
    if !bad_signature {
        return token;
    }
    let mut parts: Vec<_> = token.split('.').map(str::to_owned).collect();
    let mut signature = URL_SAFE_NO_PAD.decode(&parts[2]).unwrap();
    signature[0] ^= 1;
    parts[2] = URL_SAFE_NO_PAD.encode(signature);
    parts.join(".")
}
fn reply(stream: &mut TcpStream, status: u16, body: &str, location: Option<&str>) {
    let _ = write!(stream, "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}\r\n{body}", body.len(), location.map(|url|format!("Location: {url}\r\n")).unwrap_or_default());
}
impl Provider {
    pub(in crate::core) fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let issuer = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(Mutex::new(ProviderState {
            refresh_status: 200,
            refresh_token: Some("refresh-new"),
            subject: "subject".into(),
            expires_in: 600,
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (server_issuer, server_state, server_stop) =
            (issuer.clone(), state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut requests = Vec::new();
            while !server_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let (issuer, state, stop) = (
                            server_issuer.clone(),
                            server_state.clone(),
                            server_stop.clone(),
                        );
                        requests.push(std::thread::spawn(move || {
                            stream.set_nonblocking(false).unwrap();
                            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut line = String::new();
                            if reader.read_line(&mut line).is_err() { return; }
                            let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                            let mut length = 0;
                            loop {
                                line.clear();
                                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" { break; }
                                if let Some((key, value)) = line.split_once(':') {
                                    if key.eq_ignore_ascii_case("content-length") { length = value.trim().parse::<usize>().unwrap(); }
                                }
                            }
                            let mut body = vec![0;length];
                            if reader.read_exact(&mut body).is_err() { return; }
                            let url = url::Url::parse(&format!("{issuer}{target}")).unwrap();
                            let stall = {
                                let state = state.lock().unwrap();
                                if state.stall == url.path() {
                                    Some((false, state.stall_reached.clone()))
                                } else if state.stall.strip_prefix("body") == Some(url.path()) {
                                    Some((true, state.stall_reached.clone()))
                                } else {
                                    None
                                }
                            };
                            if let Some((body, reached)) = stall {
                                if body {
                                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{");
                                }
                                if let Some(reached) = reached {
                                    let _ = reached.send(());
                                }
                                while !stop.load(Ordering::SeqCst) { std::thread::sleep(Duration::from_millis(5)); }
                                return;
                            }
                            match url.path() {
                                "/.well-known/openid-configuration" => {
                                    let state = state.lock().unwrap();
                                    let supported = state.scopes_supported.clone();
                                    let mut discovery = json!({"issuer":issuer,"authorization_endpoint":format!("{issuer}/authorize{}", state.authorization_query),"token_endpoint":format!("{issuer}/token"),"jwks_uri":format!("{issuer}/jwks")});
                                    if state.omit_authorization_endpoint {
                                        discovery.as_object_mut().unwrap().remove("authorization_endpoint");
                                    }
                                    if let Some(scopes) = supported { discovery["scopes_supported"] = json!(scopes); }
                                    reply(&mut stream,200,&discovery.to_string(),None);
                                }
                                "/jwks" => {
                                    if state.lock().unwrap().jwks_unavailable {
                                        reply(&mut stream,503,"{}",None);
                                        return;
                                    }
                                    let der = include_bytes!("fixtures/ec-public.der");
                                    let point = &der[der.len()-65..];
                                    let keys = json!({"keys":[{"kty":"EC","crv":"P-256","alg":"ES256","use":"sig","kid":"login-key","x":URL_SAFE_NO_PAD.encode(&point[1..33]),"y":URL_SAFE_NO_PAD.encode(&point[33..])}]});
                                    reply(&mut stream,200,&keys.to_string(),None);
                                    if let Some(served) = state.lock().unwrap().jwks_served.take() {
                                        let _ = served.send(());
                                    }
                                }
                                "/authorize" => {
                                    let params: HashMap<_,_> = url.query_pairs().into_owned().collect();
                                    let mut state = state.lock().unwrap();
                                    state.authorization_requests += 1;
                                    state.requested_scopes = params["scope"].clone();
                                    state.requested_prompts = url.query_pairs().filter(|(name, _)| name == "prompt").map(|(_, value)| value.into_owned()).collect();
                                    state.challenge = params["code_challenge"].clone();
                                    state.redirect = params["redirect_uri"].clone();
                                    state.nonce = params["nonce"].clone();
                                    assert_eq!(params["code_challenge_method"], "S256");
                                    let mut callback = url::Url::parse(&state.redirect).unwrap();
                                    if state.reject_code {
                                        // Send unrelated requests to the same active callback before the legitimate redirect.
                                        let address = callback.socket_addrs(|| None).unwrap()[0];
                                        for target in ["/favicon.ico", "/callback?state=stale&code=private-stale-code"] {
                                            let mut socket = TcpStream::connect(address).unwrap();
                                            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                                            write!(socket, "GET {target} HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
                                            let response = crate::plugins::read_http_response(&mut socket).unwrap();
                                            assert_eq!(response.status, 400);
                                            assert!(!response.body.contains("private-stale-code"));
                                        }
                                    }
                                    callback.query_pairs_mut().append_pair("state", &params["state"]).append_pair("code", "authorization-code");
                                    reply(&mut stream,302,"",Some(callback.as_str()));
                                }
                                "/token" => {
                                    let gate = state.lock().unwrap().token_gate.take();
                                    if let Some((arrived, release)) = gate {
                                        if arrived.send(()).is_err() || release.recv_timeout(Duration::from_secs(8)).is_err() {
                                            return;
                                        }
                                    }
                                    let params: HashMap<_,_> = url::form_urlencoded::parse(&body).into_owned().collect();
                                    let mut state = state.lock().unwrap();
                                    if params["grant_type"] == "refresh_token" {
                                        state.refresh_requests += 1;
                                        if state.required_refresh_token.is_some_and(|required| params["refresh_token"] != required) {
                                            reply(&mut stream, 400, r#"{"error":"invalid_grant"}"#, None);
                                            return;
                                        }
                                        if let Some(error) = state.refresh_error {
                                            reply(&mut stream,state.refresh_status,&json!({"error":error,"error_description":"Private provider detail"}).to_string(),None);
                                            return;
                                        }
                                        if state.refresh_status != 200 { reply(&mut stream,state.refresh_status,"{}",None);return; }
                                    } else {
                                        state.code_requests += 1;
                                        assert_eq!(params["code"], "authorization-code");
                                        assert_eq!(params["redirect_uri"], state.redirect);
                                        assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(params["code_verifier"].as_bytes())), state.challenge);
                                        if state.reject_code {
                                            reply(&mut stream,200,&json!({"error":"invalid_grant","id_token":sign(&issuer,&state.subject,Some(&state.nonce),state.expires_in,false)}).to_string(),None);
                                            return;
                                        }
                                    }
                                    let nonce = if state.bad_nonce { "incorrect" } else { &state.nonce };
                                    let mut body = json!({"id_token":sign(&issuer,&state.subject,(!state.omit_nonce).then_some(nonce),state.expires_in,state.bad_signature)});
                                    if let Some(token) = state.refresh_token { body["refresh_token"] = json!(token); }
                                    reply(&mut stream,200,&body.to_string(),None);
                                }
                                _ => reply(&mut stream,404,"{}",None),
                            }
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) => panic!("provider: {error}"),
                }
            }
            for request in requests {
                request.join().unwrap();
            }
        });
        Self {
            issuer,
            state,
            stop,
            thread: Some(thread),
        }
    }
    pub(in crate::core) fn config(&self) -> Value {
        json!({"url":"https://hub.example.com/team","issuer":self.issuer,"clientId":"client","redirectPort":0})
    }
    pub(in crate::core) fn gate_refresh_without_account_selection(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, wait) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let mut state = self.state.lock().unwrap();
        state.token_gate = Some((arrived, blocked));
        state.omit_authorization_endpoint = true;
        (wait, release)
    }

    fn seed(&self, dir: &Path, expires: u64) -> String {
        self.seed_for_hub(dir, "https://hub.example.com/team", expires)
    }

    pub(in crate::core) fn seed_for_hub(&self, dir: &Path, endpoint: &str, expires: u64) -> String {
        let token = sign(&self.issuer, "subject", Some(""), 600, false);
        let cache = json!({"hub_endpoint":endpoint,"issuer":self.issuer,"client_id":"client","id_token":token,"refresh_token":"refresh-old","token_sha256":hash(&token),"expires_at":expires,"verified_principal_id":format!("{}#subject",self.issuer),"verified_user":"alice"});
        crate::support::atomic_write_with_mode(
            &cache_path(dir, "work").unwrap(),
            cache.to_string().as_bytes(),
            Some(0o600),
        )
        .unwrap();
        token
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn refresh(dir: &Path, config: &Value, rejected: Option<&str>) -> Result<LoginResult, String> {
    recover_cancellable(
        dir,
        "work",
        config,
        rejected,
        false,
        false,
        (&|| false, None),
    )
}
fn read(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(cache_path(dir, "work").unwrap()).unwrap()).unwrap()
}
struct Worker {
    child: Option<Child>,
    deadline: Instant,
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = crate::support::teardown_child_group(child);
        }
    }
}
fn worker(dir: &Path, config: &Value, rejected: Option<&str>, timeout: u64) -> Worker {
    worker_with_lock_dir(dir, dir, config, rejected, timeout)
}

fn worker_with_lock_dir(
    dir: &Path,
    lock_dir: &Path,
    config: &Value,
    rejected: Option<&str>,
    timeout: u64,
) -> Worker {
    fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let opener = dir.join("browser.py");
    fs::write(&opener,"#!/usr/bin/env python3\n# purpose: Follow the fixture's real HTTP PKCE callback.\n# usage: browser.py AUTHORIZATION_URL\n# effects: Loopback HTTP only.\n# requires: python3 standard library.\nimport os, sys, time, urllib.request\nwith open(__file__+'.pid','w') as record: record.write(str(os.getpid()))\nif os.environ.get('CITO_LOGIN_TEST_BROWSER_WAIT') == '1': time.sleep(60)\nwith urllib.request.urlopen(sys.argv[-1], timeout=5) as response: response.read()\n").unwrap();
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .process_group(0)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args([
            "--exact",
            "core::login::tests::login_worker",
            "--ignored",
            "--nocapture",
        ])
        .env("HOME", dir.join("home"))
        .env("CITO_STATE_DIR", dir)
        .env("CITO_TEST_OIDC_LOCK_DIR", lock_dir)
        .env("CITO_TEST_OWNER_PID", std::process::id().to_string())
        .env(
            "PYTHONPATH",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/watchdog"),
        )
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("CITO_CONFIG_PATH", dir.join("config.json"))
        .env("CITO_BROWSER_BIN", opener)
        .env(
            "CITO_LOGIN_TEST_BROWSER_WAIT",
            if config["test_browser_wait"] == true {
                "1"
            } else {
                "0"
            },
        )
        .env("CITO_LOGIN_TEST_DIR", dir)
        .env("CITO_LOGIN_TEST_TIMEOUT_MS", timeout.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some(rejected) = rejected {
        command.env("CITO_LOGIN_TEST_REJECTED", rejected);
    }
    let _ = fs::remove_file(dir.join("cancel.sock"));
    let _ = fs::remove_file(dir.join("result.json"));
    let _ = fs::remove_file(dir.join("cancel.ready"));
    let until = Instant::now() + Duration::from_secs(2);
    let process = Worker {
        child: Some(command.spawn().unwrap()),
        deadline: until + Duration::from_millis(timeout),
    };
    while !dir.join("cancel.ready").exists() {
        assert!(
            Instant::now() < until,
            "Worker cancellation endpoint missing"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    process
}
fn result(dir: &Path, mut process: Worker) -> Value {
    assert!(
        crate::support::wait_child_exit(
            process.child.as_ref().unwrap(),
            process.deadline.saturating_duration_since(Instant::now()),
        )
        .unwrap(),
        "Login worker exceeded its deadline"
    );
    let status = crate::support::teardown_child_group(&mut process.child.take().unwrap()).unwrap();
    assert!(status.success(), "Login worker failed: {status}");
    serde_json::from_slice(&fs::read(dir.join("result.json")).unwrap()).unwrap()
}
#[test]
#[ignore = "isolated login process invoked by native OIDC tests"]
fn login_worker() {
    let dir = PathBuf::from(std::env::var("CITO_LOGIN_TEST_DIR").unwrap());
    let config: Value =
        serde_json::from_slice(&fs::read(dir.join("config.json")).unwrap()).unwrap();
    let settings = Settings::new(&config).unwrap();
    let timeout = std::env::var("CITO_LOGIN_TEST_TIMEOUT_MS")
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let cancel_socket = std::os::unix::net::UnixDatagram::bind(dir.join("cancel.sock")).unwrap();
    cancel_socket.set_nonblocking(true).unwrap();
    fs::write(dir.join("cancel.ready"), b"").unwrap();
    let is_cancelled = std::cell::Cell::new(false);
    let cancelled = || {
        if cancel_socket.recv(&mut [0u8; 1]).is_ok() {
            is_cancelled.set(true);
        }
        is_cancelled.get()
    };
    let deadline = Deadline {
        cancellation_fd: Some(cancel_socket.as_raw_fd()),
        at: Instant::now() + Duration::from_millis(timeout),
        cancelled: &cancelled,
    };
    let rejected = std::env::var("CITO_LOGIN_TEST_REJECTED").ok();
    let hub_endpoint = Settings::cache_endpoint(&config).unwrap();
    let current = read_cache(&cache_path(&dir, "work").unwrap(), &settings, &hub_endpoint)
        .ok()
        .flatten();
    let hash = if config["reuse_fresh"] == true {
        None
    } else {
        rejected.as_deref().or_else(|| {
            current
                .as_ref()
                .and_then(|value| value["token_sha256"].as_str())
        })
    };
    let outcome = recover_inner(
        &dir,
        "work",
        (&settings, &hub_endpoint),
        hash,
        true,
        config["force_account_select"] == true,
        &deadline,
    );
    let value = match outcome {
        Ok((token, identity)) => json!({"token":token,"identity":identity}),
        Err(error) => json!({"error":error}),
    };
    fs::write(dir.join("result.json"), value.to_string()).unwrap();
}

#[test]
fn headless_login_races_callbacks_and_still_checks_pkce_and_nonce() {
    for (paste, deny, bad_nonce) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.state.lock().unwrap().bad_nonce = bad_nonce;
        let callback = HeadlessCallback::new().unwrap();
        let config = provider.config();
        let settings = Settings::new(&config).unwrap();
        let hub_endpoint = Settings::cache_endpoint(&config).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                super::recover_inner(
                    &dir.0,
                    "work",
                    (&settings, &hub_endpoint),
                    None,
                    LoginMode::Headless(&callback),
                    true,
                    (
                        &Deadline {
                            at: deadline,
                            cancelled: &|| false,
                            cancellation_fd: None,
                        },
                        &dir.0.join("config.json"),
                    ),
                )
            });
            let authorization = loop {
                if let Some(url) = callback.status().unwrap()["authorization_url"].as_str() {
                    break url.to_owned();
                }
                assert!(Instant::now() < deadline, "Callback never became ready");
                std::thread::sleep(Duration::from_millis(2));
            };
            // Follow discovery's actual authorization URL but do not follow
            // the redirect, so either ingress can submit the same response.
            let response = ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(Duration::from_secs(2))
                .build()
                .get(&authorization)
                .call()
                .unwrap();
            let mut url = url::Url::parse(response.header("Location").unwrap()).unwrap();
            let addr = url.socket_addrs(|| None).unwrap()[0];
            let state = url
                .query_pairs()
                .find(|(name, _)| name == "state")
                .unwrap()
                .1
                .into_owned();
            for query in [
                "state=wrong&code=no".into(),
                format!("state={state}&code=x&error=access_denied"),
                format!("state={state}&state={state}&code=x"),
                format!("state={state}&code=%zz"),
            ] {
                let mut noise = url.clone();
                noise.set_query(Some(&query));
                assert!(!callback.paste(noise.as_str()).unwrap());
                let mut noise_peer = TcpStream::connect(addr).unwrap();
                noise_peer
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                write!(noise_peer, "GET /callback?{query} HTTP/1.1\r\n\r\n").unwrap();
                noise_peer.shutdown(std::net::Shutdown::Write).unwrap();
                assert_eq!(
                    crate::plugins::read_http_response(&mut noise_peer)
                        .unwrap()
                        .status,
                    400
                );
            }
            if deny {
                url.query_pairs_mut()
                    .clear()
                    .append_pair("state", &state)
                    .append_pair("error", "access_denied");
            }
            if paste {
                let mut slow = TcpStream::connect(addr).unwrap();
                slow.set_read_timeout(Some(Duration::from_millis(400)))
                    .unwrap();
                slow.write_all(b"GET /callback HTTP/1.1\r\nX-Slow: ")
                    .unwrap();
                assert!(callback.paste(url.as_str()).unwrap());
                assert!(!callback.paste(url.as_str()).unwrap());
                // The daemon must retire a stalled HTTP peer without waiting
                // for the full 500 ms header deadline once paste wins.
                match slow.read(&mut [0]) {
                    Ok(0) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                    other => panic!("Slow peer delayed paste settlement: {other:?}"),
                }
                if deny {
                    assert!(worker
                        .join()
                        .unwrap()
                        .unwrap_err()
                        .contains("access denied"));
                } else if bad_nonce {
                    assert!(worker
                        .join()
                        .unwrap()
                        .unwrap_err()
                        .contains("nonce mismatch"));
                } else {
                    worker.join().unwrap().unwrap();
                }
            } else {
                let mut peer = TcpStream::connect(addr).unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                write!(
                    peer,
                    "GET /callback?{} HTTP/1.1\r\n\r\n",
                    url.query().unwrap()
                )
                .unwrap();
                peer.shutdown(std::net::Shutdown::Write).unwrap();
                assert_eq!(
                    crate::plugins::read_http_response(&mut peer)
                        .unwrap()
                        .status,
                    200
                );
                assert!(!callback.paste(url.as_str()).unwrap());
                worker.join().unwrap().unwrap();
            }
        });
        let cache = cache_path(&dir.0, "work").unwrap();
        if deny || bad_nonce {
            assert!(!cache.exists());
        } else {
            assert_eq!(
                cache.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let observed = provider.state.lock().unwrap();
        assert_eq!(observed.requested_prompts, ["select_account"]);
        assert_eq!(observed.code_requests, usize::from(!deny));
    }
}

#[test]
fn switch_account_bypasses_fresh_cache_and_refresh_and_requests_account_picker() {
    for expires in [0, crate::plugins::now_ms() / 1000 + 600] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, expires);
        let mut config = provider.config();
        config["force_account_select"] = json!(true);
        config["reuse_fresh"] = json!(true);
        provider.state.lock().unwrap().authorization_query = "?prompt=none&prompt=consent".into();
        let value = result(&dir.0, worker(&dir.0, &config, None, 3000));
        assert!(value.get("error").is_none(), "{value}");
        let state = provider.state.lock().unwrap();
        assert_eq!(state.refresh_requests, 0);
        assert_eq!(state.authorization_requests, 1);
        assert_eq!(state.requested_prompts, ["select_account"]);
    }
}
#[test]
fn real_pkce_scopes_signature_nonce_and_private_publication() {
    for (scopes, expected) in [
        (None, "openid email"),
        (Some(vec!["openid", "email"]), "openid email"),
        (Some(vec!["openid", "profile"]), "openid profile"),
    ] {
        let dir = Temp::new();
        let provider = Provider::new();
        let mut config = provider.config();
        provider.state.lock().unwrap().scopes_supported =
            Some(vec!["openid".into(), "email".into()]);
        if let Some(scopes) = scopes {
            config["scopes"] = json!(scopes);
        }
        let value = result(&dir.0, worker(&dir.0, &config, None, 3000));
        assert!(value.get("error").is_none(), "{value}");
        let state = provider.state.lock().unwrap();
        assert_eq!(state.requested_scopes, expected);
        assert_eq!(state.code_requests, 1);
        assert_eq!(state.challenge.len(), 43);
        drop(state);
        let cache = read(&dir.0);
        assert_eq!(cache["verified_user"], "alice");
        assert_eq!(
            cache["verified_principal_id"],
            format!("oidc:{}|subject", provider.issuer)
        );
        assert_eq!(
            fs::metadata(cache_path(&dir.0, "work").unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            offline_identity(&dir.0, "work", &config).unwrap()["principal_id"],
            cache["verified_principal_id"]
        );
    }
}
#[test]
fn interactive_login_replaces_unreadable_cache() {
    let dir = Temp::new();
    let provider = Provider::new();
    let config = provider.config();
    let path = cache_path(&dir.0, "work").unwrap();
    fs::write(&path, b"unreadable").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&path).is_err_and(|err| err.kind() == std::io::ErrorKind::PermissionDenied) {
        assert!(refresh(&dir.0, &config, None)
            .unwrap_err()
            .contains("Cannot read OIDC cache"));
    }
    let value = result(&dir.0, worker(&dir.0, &config, None, 3000));
    assert_eq!(value["identity"]["owner_user"], "alice", "{value}");
    assert_eq!(
        offline_identity(&dir.0, "work", &config).unwrap()["owner_user"],
        "alice"
    );
}
#[test]
fn oversized_id_token_cannot_replace_a_usable_cache() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, crate::plugins::now_ms() / 1000 + 600);
    let path = cache_path(&dir.0, "work").unwrap();
    let mut cache = read(&dir.0);
    let deadline = Deadline {
        cancellation_fd: None,
        at: Instant::now() + LOGIN_TIMEOUT,
        cancelled: &|| false,
    };
    let mut token = "x".repeat(32 * 1024);
    for admitted in [true, false] {
        cache["id_token"] = json!(token);
        cache["token_sha256"] = json!(hash(&token));
        assert_eq!(publish(&path, &cache, &deadline).is_ok(), admitted);
        assert_eq!(read(&dir.0)["id_token"].as_str().unwrap().len(), 32 * 1024);
        token.push('x');
    }
    // A legacy cache can predate the publication limit.
    fs::write(path, cache.to_string()).unwrap();
    assert!(offline_identity(&dir.0, "work", &provider.config()).is_none());
}
#[test]
fn cache_publication_obeys_the_readers_byte_limit() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, crate::plugins::now_ms() / 1000 + 600);
    let path = cache_path(&dir.0, "work").unwrap();
    let mut cache = read(&dir.0);
    cache["refresh_token"] = json!("");
    let length = MAX_JSON as usize - cache.to_string().len();
    let deadline = Deadline {
        cancellation_fd: None,
        at: Instant::now() + LOGIN_TIMEOUT,
        cancelled: &|| false,
    };
    cache["refresh_token"] = json!("x".repeat(length));
    publish(&path, &cache, &deadline).unwrap();
    cache["refresh_token"] = json!("x".repeat(length + 1));
    assert!(publish(&path, &cache, &deadline).is_err());
    assert_eq!(fs::metadata(&path).unwrap().len(), MAX_JSON);
    assert!(offline_identity(&dir.0, "work", &provider.config()).is_some());
}
#[test]
fn refresh_identity_and_rejected_bearer_generation() {
    let dir = Temp::new();
    let provider = Provider::new();
    let token = provider.seed(&dir.0, crate::plugins::now_ms() / 1000 + 600);
    provider.state.lock().unwrap().refresh_token = None;
    let rejected = hash(&token);
    let value = refresh(&dir.0, &provider.config(), Some(&rejected)).unwrap();
    assert_ne!(value.0, token);
    assert_eq!(read(&dir.0)["refresh_token"], "refresh-old");
    assert_eq!(
        refresh(&dir.0, &provider.config(), Some(&rejected))
            .unwrap()
            .0,
        value.0
    );
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 1);
}

#[test]
fn refresh_keeps_rotation_across_a_jwks_outage_and_retries_with_it() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, 0);
    let mut expected = read(&dir.0);
    {
        let mut state = provider.state.lock().unwrap();
        state.required_refresh_token = Some("refresh-old");
        state.jwks_unavailable = true;
    }
    let error = refresh(&dir.0, &provider.config(), None).unwrap_err();
    assert!(error.starts_with("AUTH_UNAVAILABLE: JWKS"), "{error}");
    expected["refresh_token"] = json!("refresh-new");
    assert_eq!(read(&dir.0), expected);
    {
        let mut state = provider.state.lock().unwrap();
        state.required_refresh_token = Some("refresh-new");
        state.refresh_token = Some("refresh-next");
        state.jwks_unavailable = false;
    }
    let (token, identity) = refresh(&dir.0, &provider.config(), None).unwrap();
    let cache = read(&dir.0);
    assert_ne!(cache["id_token"], expected["id_token"]);
    assert_eq!(cache["id_token"], token);
    assert_eq!(cache["verified_principal_id"], identity["principal_id"]);
    assert_eq!(cache["refresh_token"], "refresh-next");
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 2);
}

#[test]
fn empty_refresh_token_preserves_the_previous_credential() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, 0);
    let previous = read(&dir.0);
    provider.state.lock().unwrap().refresh_token = Some("");

    let (token, _) = refresh(&dir.0, &provider.config(), None).unwrap();
    let cache = read(&dir.0);
    assert_eq!(cache["id_token"], token);
    assert_eq!(cache["refresh_token"], previous["refresh_token"]);
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 1);
}

#[test]
fn refresh_rejects_subject_nonce_and_expiry_changes_without_replacing_cache() {
    for failure in ["subject", "nonce", "expired"] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, 0);
        let before = read(&dir.0);
        {
            let mut state = provider.state.lock().unwrap();
            match failure {
                "subject" => state.subject = "changed".into(),
                "nonce" => state.bad_nonce = true,
                _ => state.expires_in = -1,
            }
        }
        let error = refresh(&dir.0, &provider.config(), None).unwrap_err();
        assert!(error.contains(failure), "{failure}: {error}");
        assert_eq!(read(&dir.0), before);
    }
}

#[test]
fn optional_refresh_nonce_does_not_discard_the_original_nonce() {
    let dir = Temp::new();
    let provider = Provider::new();
    let config = provider.config();
    let login = result(&dir.0, worker(&dir.0, &config, None, 3000));
    let login_token = login["token"].as_str().unwrap();
    provider.state.lock().unwrap().omit_nonce = true;
    let (refreshed, _) = refresh(&dir.0, &config, Some(&hash(login_token))).unwrap();
    assert!(unverified_payload(&refreshed)
        .unwrap()
        .get("nonce")
        .is_none());
    provider.state.lock().unwrap().omit_nonce = false;
    let (restored, _) = refresh(&dir.0, &config, Some(&hash(&refreshed))).unwrap();
    assert_eq!(
        unverified_payload(&restored).unwrap()["nonce"],
        unverified_payload(login_token).unwrap()["nonce"]
    );
}
#[test]
fn fresh_cache_refreshes_only_after_definitive_token_rejection() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, crate::plugins::now_ms() / 1000 + 600);
    let path = cache_path(&dir.0, "work").unwrap();
    let mut cache = read(&dir.0);
    let invalid = sign(&provider.issuer, "subject", Some(""), 600, true);
    cache["id_token"] = json!(invalid);
    cache["token_sha256"] = json!(hash(&invalid));
    fs::write(&path, cache.to_string()).unwrap();
    let recover = || refresh(&dir.0, &provider.config(), None);

    provider.state.lock().unwrap().jwks_unavailable = true;
    assert!(recover().unwrap_err().starts_with("AUTH_UNAVAILABLE:"));
    assert_eq!(read(&dir.0), cache);
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 0);

    provider.state.lock().unwrap().jwks_unavailable = false;
    let (token, identity) = recover().unwrap();
    assert_ne!(token, invalid);
    assert_eq!(
        identity["principal_id"],
        format!("oidc:{}|subject", provider.issuer)
    );
    assert_eq!(read(&dir.0)["id_token"], token);
    let state = provider.state.lock().unwrap();
    assert_eq!(state.refresh_requests, 1);
    assert_eq!(state.authorization_requests, 0);
}

#[test]
fn cache_publication_waits_for_the_config_lock_held_by_another_process() {
    let dir = Temp::new();
    let provider = Provider::new();
    let previous = provider.seed(&dir.0, 0);
    let path = cache_path(&dir.0, "work").unwrap();
    let before = fs::read(&path).unwrap();
    let (reached, reached_rx) = std::sync::mpsc::channel();
    provider.state.lock().unwrap().jwks_served = Some(reached);
    let lock = FileLock::acquire(&dir.0.join("config.json.lock")).unwrap();
    let process = worker(&dir.0, &provider.config(), None, 3000);
    // The child must have reached verification rather than waiting before refresh.
    reached_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 1);
    assert!(!crate::support::wait_child_exit(
        process.child.as_ref().unwrap(),
        Duration::from_millis(200)
    )
    .unwrap());
    assert_eq!(fs::read(path).unwrap(), before);
    drop(lock);
    let outcome = result(&dir.0, process);
    assert!(outcome["token"].is_string(), "{outcome}");
    assert_ne!(outcome["token"], previous);
    assert_eq!(read(&dir.0)["id_token"], outcome["token"]);
    assert_eq!(provider.state.lock().unwrap().authorization_requests, 0);
}

#[test]
fn cancellation_ends_config_publication_wait_without_the_lock_being_released() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, 0);
    let before = read(&dir.0);
    let (verified, reached) = std::sync::mpsc::channel();
    provider.state.lock().unwrap().jwks_served = Some(verified);
    let lock = FileLock::acquire(&dir.0.join("config.json.lock")).unwrap();
    let process = worker(&dir.0, &provider.config(), None, 4000);
    reached.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!crate::support::wait_child_exit(
        process.child.as_ref().unwrap(),
        Duration::from_millis(150),
    )
    .unwrap());
    let socket = std::os::unix::net::UnixDatagram::unbound().unwrap();
    socket.send_to(b"!", dir.0.join("cancel.sock")).unwrap();
    assert!(crate::support::wait_child_exit(
        process.child.as_ref().unwrap(),
        Duration::from_secs(2),
    )
    .unwrap());
    let outcome = result(&dir.0, process);
    assert_eq!(outcome["error"], "OIDC_LOGIN_TIMEOUT: OIDC login cancelled");
    assert_eq!(read(&dir.0), before);
    drop(lock);
}

#[test]
fn concurrent_expired_cache_waiters_refresh_once() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, 0);
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let workers: Vec<_> = (0..3)
        .map(|_| {
            let path = dir.0.clone();
            let config = provider.config();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                refresh(&path, &config, None).unwrap().0
            })
        })
        .collect();
    barrier.wait();
    let tokens: Vec<_> = workers
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert!(tokens.iter().all(|token| *token == tokens[0]));
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 1);
}
#[test]
fn concurrent_unexpired_rejection_waiters_reuse_one_verified_winner() {
    let dir = Temp::new();
    let provider = Provider::new();
    let token = provider.seed(&dir.0, crate::plugins::now_ms() / 1000 + 600);
    let rejected = hash(&token);
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let workers: Vec<_> = (0..3)
        .map(|_| {
            let path = dir.0.clone();
            let config = provider.config();
            let barrier = barrier.clone();
            let rejected = rejected.clone();
            std::thread::spawn(move || {
                barrier.wait();
                refresh(&path, &config, Some(&rejected)).unwrap()
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = workers
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert!(results.iter().all(|result| result == &results[0]));
    assert_ne!(results[0].0, token);
    let state = provider.state.lock().unwrap();
    assert_eq!(state.refresh_requests, 1);
    assert_eq!(state.authorization_requests, 0);
}
#[test]
fn refresh_rejection_uses_pkce_without_inheriting_old_refresh() {
    for (status, error) in [
        (200, Some("invalid_grant")),
        (400, Some("invalid_grant")),
        (401, Some("invalid_grant")),
        (400, None),
        (401, None),
    ] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, 0);
        {
            let mut state = provider.state.lock().unwrap();
            state.refresh_status = status;
            state.refresh_error = error;
            state.refresh_token = None;
            state.subject = "changed".into();
        }
        let value = result(&dir.0, worker(&dir.0, &provider.config(), None, 3000));
        assert!(value.get("error").is_none(), "{value}");
        assert!(read(&dir.0)["refresh_token"].is_null());
        let state = provider.state.lock().unwrap();
        assert_eq!(state.authorization_requests, 1);
        assert_eq!(state.refresh_requests, 1);
    }
}
#[test]
fn invalid_grant_retires_only_the_expired_caches_refresh_credential() {
    for status in [200, 400, 401] {
        let dir = Temp::new();
        let provider = Provider::new();
        let config = provider.config();
        provider.seed(&dir.0, 0);
        let mut expected = read(&dir.0);
        let identity = offline_identity(&dir.0, "work", &config).unwrap();
        {
            let mut state = provider.state.lock().unwrap();
            state.refresh_status = status;
            state.refresh_error = Some("invalid_grant");
        }
        expected["refresh_token"] = Value::Null;
        for _ in 0..2 {
            assert_eq!(
                refresh(&dir.0, &config, None).unwrap_err(),
                "UNAUTHORIZED: OIDC login required"
            );
            assert_eq!(read(&dir.0), expected);
            assert_eq!(
                offline_identity(&dir.0, "work", &config),
                Some(identity.clone())
            );
        }
        let state = provider.state.lock().unwrap();
        assert_eq!(state.refresh_requests, 1);
        assert_eq!(state.authorization_requests, 0);
    }
}

#[test]
fn failed_pkce_exchange_does_not_restore_the_retired_refresh_credential() {
    let dir = Temp::new();
    let provider = Provider::new();
    provider.seed(&dir.0, 0);
    let mut expected = read(&dir.0);
    {
        let mut state = provider.state.lock().unwrap();
        state.refresh_error = Some("invalid_grant");
        state.reject_code = true;
    }
    let value = result(&dir.0, worker(&dir.0, &provider.config(), None, 3000));
    assert_eq!(value["error"], "UNAUTHORIZED: OIDC token exchange rejected");
    expected["refresh_token"] = Value::Null;
    assert_eq!(read(&dir.0), expected);
    assert_eq!(provider.state.lock().unwrap().code_requests, 1);
}

#[test]
fn nondefinitive_refresh_errors_preserve_previous_verified_cache() {
    for (status, error, expected) in [
        (200, Some("invalid_client"), "OIDC token exchange rejected"),
        (400, None, "OIDC login required"),
        (401, Some("invalid_client"), "OIDC login required"),
        (503, Some("invalid_grant"), "AUTH_UNAVAILABLE"),
    ] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, 0);
        let path = cache_path(&dir.0, "work").unwrap();
        let before = fs::read(&path).unwrap();
        {
            let mut state = provider.state.lock().unwrap();
            state.refresh_status = status;
            state.refresh_error = error;
        }
        let actual = refresh(&dir.0, &provider.config(), None).unwrap_err();
        assert!(actual.contains(expected), "{status}: {actual}");
        assert!(!actual.contains("Private provider detail"));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(provider.state.lock().unwrap().authorization_requests, 0);
    }
}
#[test]
fn invalid_signature_nonce_and_missing_openid_never_publish() {
    for failure in ["signature", "nonce", "openid", "expired"] {
        let dir = Temp::new();
        let provider = Provider::new();
        {
            let mut state = provider.state.lock().unwrap();
            state.bad_signature = failure == "signature";
            state.bad_nonce = failure == "nonce";
            if failure == "expired" {
                state.expires_in = -1;
            }
            if failure == "openid" {
                state.scopes_supported = Some(vec!["profile".into()]);
            }
        }
        let value = result(&dir.0, worker(&dir.0, &provider.config(), None, 3000));
        assert!(value.get("error").is_some(), "{failure}: {value}");
        assert!(!cache_path(&dir.0, "work").unwrap().exists());
        if failure == "openid" {
            assert_eq!(provider.state.lock().unwrap().authorization_requests, 0);
        }
    }
}
#[test]
fn cache_binding_reuses_equivalent_urls_but_rejects_repoints_and_unbound_records() {
    let dir = Temp::new();
    let provider = Provider::new();
    let token = provider.seed(&dir.0, crate::support::now_ms() / 1000 + 600);
    let mut config = provider.config();
    config["url"] = json!("HTTPS://HUB.EXAMPLE.COM:443/team/");
    assert_eq!(refresh(&dir.0, &config, None).unwrap().0, token);
    assert!(offline_identity(&dir.0, "work", &config).is_some());

    let seeded = read(&dir.0);
    config["url"] = json!("https://hub.example.com/other-team");
    assert!(offline_identity(&dir.0, "work", &config).is_none());
    assert!(refresh(&dir.0, &config, None)
        .unwrap_err()
        .contains("login required"));
    assert_eq!(read(&dir.0), seeded);
    let mut unbound = seeded;
    unbound.as_object_mut().unwrap().remove("hub_endpoint");
    fs::write(cache_path(&dir.0, "work").unwrap(), unbound.to_string()).unwrap();
    let original = provider.config();
    assert!(offline_identity(&dir.0, "work", &original).is_none());
    assert!(refresh(&dir.0, &original, None)
        .unwrap_err()
        .contains("login required"));
    assert_eq!(provider.state.lock().unwrap().refresh_requests, 0);
}

#[test]
fn scopes_and_cache_identity_validation_are_hub_local() {
    let dir = Temp::new();
    let provider = Provider::new();
    let config = provider.config();
    provider.seed(&dir.0, 0);
    fs::write(dir.0.join("oidc-token.json"), "legacy").unwrap();
    assert!(offline_identity(&dir.0, "work", &config).is_some());
    fs::set_permissions(
        cache_path(&dir.0, "work").unwrap(),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(offline_identity(&dir.0, "work", &config).is_none());
    fs::set_permissions(
        cache_path(&dir.0, "work").unwrap(),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(offline_identity(&dir.0, "other", &config).is_none());
    assert!(offline_identity(
        &dir.0,
        "work",
        &json!({"url":config["url"],"issuer":provider.issuer,"clientId":"other"})
    )
    .is_none());
    let mut cache = read(&dir.0);
    cache["id_token"] = json!("changed");
    fs::write(cache_path(&dir.0, "work").unwrap(), cache.to_string()).unwrap();
    assert!(offline_identity(&dir.0, "work", &config).is_none());
    assert_eq!(
        fs::read_to_string(dir.0.join("oidc-token.json")).unwrap(),
        "legacy"
    );
    for scopes in [json!([]), json!(["email"]), json!(["openid", "bad scope"])] {
        let mut config = config.clone();
        config["scopes"] = scopes;
        assert!(Settings::new(&config).is_err());
    }
    let settings = Settings::new(&config).unwrap();
    assert_eq!(
        settings.scopes(&json!({})).unwrap(),
        "openid profile email offline_access"
    );
}
#[test]
fn callback_drains_browser_headers_and_delivers_each_status_card_to_eof() {
    for (query, status, title, heading, detail, light_accent, dark_accent) in [
        (
            "state=expected&code=private-authorization-code",
            200,
            "Authorization Code Received",
            "Authorization code received",
            "Return to Cito to see whether sign-in succeeded. You may close this window.",
            "#0057BF",
            "#8DC9FF",
        ),
        (
            "state=expected&error=access_denied",
            400,
            "Sign-In Cancelled",
            "Sign-in was cancelled",
            "Sign In…",
            "#9C4200",
            "#FFB340",
        ),
        (
            "state=expected&error=temporarily_unavailable&error_description=untrusted-description",
            502,
            "Sign-In Unavailable",
            "The identity provider could not complete sign-in",
            "contact your Hub administrator",
            "#BD1A24",
            "#FF706B",
        ),
        (
            "state=expected&code=ok&error=access_denied",
            400,
            "Invalid Callback",
            "Sign-in link is no longer valid",
            "Invalid callback",
            "#BD1A24",
            "#FF706B",
        ),
        (
            "state=expected",
            400,
            "Invalid Callback",
            "Sign-in link is no longer valid",
            "Invalid callback",
            "#BD1A24",
            "#FF706B",
        ),
        (
            "state=stale&code=ok",
            400,
            "Invalid Callback",
            "Sign-in link is no longer valid",
            "Invalid callback",
            "#BD1A24",
            "#FF706B",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut browser = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        browser
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        let server = std::thread::spawn(move || {
            let outcome = callback(
                &mut stream,
                &CallbackTarget {
                    redirect: url::Url::parse("http://127.0.0.1/callback").unwrap(),
                    state: "expected".into(),
                },
                None,
                &Deadline {
                    at: Instant::now() + Duration::from_secs(2),
                    cancelled: &|| false,
                    cancellation_fd: None,
                },
            );
            assert_eq!(
                stream.read(&mut [0; 1]).unwrap(),
                0,
                "undrained request bytes"
            );
            outcome
        });
        let nl = if status == 200 { "\n" } else { "\r\n" };
        write!(
            browser,
            "GET /callback?{query} HTTP/1.1{nl}Host: localhost{nl}Cookie: fixture={}{nl}{nl}",
            "x".repeat(12 * 1024)
        )
        .unwrap();
        browser.write_all(&[b'x'; 4096]).unwrap();
        browser.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = String::new();
        browser.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with(&format!("HTTP/1.1 {status} ")));
        for header in [
            "Content-Type: text/html; charset=utf-8",
            "Cache-Control: no-store",
            "Referrer-Policy: no-referrer",
            "Connection: close",
            &format!("Content-Length: {}", body.len()),
        ] {
            assert!(headers.lines().any(|line| line == header));
        }
        assert!(body.starts_with("<!DOCTYPE html>"));
        for part in [
            &format!("<title>Cito — {title}</title>"),
            heading,
            detail,
            &format!(":root {{ --accent:{light_accent} }}"),
            &format!(
                "@media (prefers-color-scheme: dark) {{ :root {{ --accent:{dark_accent} }} }}"
            ),
            "svg { color:var(--accent) }",
            "<svg",
        ] {
            assert!(body.contains(part), "missing {part}");
        }
        for private in [
            "private-authorization-code",
            "state=expected",
            "temporarily_unavailable",
            "untrusted-description",
        ] {
            assert!(!body.contains(private));
        }
        let outcome = server.join().unwrap();
        match title {
            "Authorization Code Received" => {
                assert!(!body.contains("login complete"));
                assert_eq!(
                    outcome.unwrap().as_deref(),
                    Some("private-authorization-code")
                );
            }
            "Sign-In Cancelled" => assert!(outcome.unwrap_err().contains("cancelled")),
            "Sign-In Unavailable" => {
                assert!(!body.contains("untrusted-description"));
                assert_eq!(
                    outcome.unwrap_err(),
                    "AUTH_UNAVAILABLE: The identity provider could not complete sign-in"
                );
            }
            _ => assert_eq!(outcome.unwrap(), None),
        }
    }
}

#[test]
fn overall_deadline_includes_discovery_token_and_jwks() {
    for stall in [
        "/.well-known/openid-configuration",
        "/token",
        "/jwks",
        "body/.well-known/openid-configuration",
        "body/token",
        "body/jwks",
    ] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, 0);
        provider.state.lock().unwrap().stall = stall.into();
        let before = fs::read(cache_path(&dir.0, "work").unwrap()).unwrap();
        let began = Instant::now();
        let value = result(&dir.0, worker(&dir.0, &provider.config(), None, 200));
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("OIDC_LOGIN_TIMEOUT"),
            "{stall}: {value}"
        );
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{stall}: {:?}",
            began.elapsed()
        );
        assert_eq!(
            fs::read(cache_path(&dir.0, "work").unwrap()).unwrap(),
            before
        );
    }
}
#[test]
fn cancellation_interrupts_active_discovery_token_and_jwks_reads() {
    for stall in [
        "/.well-known/openid-configuration",
        "body/token",
        "body/jwks",
    ] {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, 0);
        let path = cache_path(&dir.0, "work").unwrap();
        let before = fs::read(&path).unwrap();
        let (signal, reached) = std::sync::mpsc::channel();
        {
            let mut state = provider.state.lock().unwrap();
            state.stall = stall.into();
            state.stall_reached = Some(signal);
        }
        let process = worker(&dir.0, &provider.config(), None, 3000);
        reached.recv_timeout(Duration::from_secs(2)).unwrap();
        if stall == "/.well-known/openid-configuration" {
            let lock =
                FileLock::acquire_interruptible(&path.with_extension("json.lock"), &mut || {
                    Err("Discovery must not hold the cache lock".into())
                })
                .unwrap();
            drop(lock);
        }
        let start = Instant::now();
        std::os::unix::net::UnixDatagram::unbound()
            .unwrap()
            .send_to(b"x", dir.0.join("cancel.sock"))
            .unwrap();
        let value = result(&dir.0, process);
        assert_eq!(
            value["error"], "OIDC_LOGIN_TIMEOUT: OIDC login cancelled",
            "{stall}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{stall}: {:?}",
            start.elapsed()
        );
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
fn cache_lock_deadline_and_cancellation_do_not_open_a_browser() {
    let dir = Temp::new();
    let provider = Provider::new();
    let deadline = Deadline {
        cancellation_fd: None,
        at: Instant::now() + LOGIN_TIMEOUT,
        cancelled: &|| false,
    };
    let path = cache_path(&dir.0, "work")
        .unwrap()
        .with_extension("json.lock");
    let lock = deadline.lock(&path).unwrap();
    // Count only the contended lock. Discovery HTTP reads also check
    // cancellation, and their fragmentation varies independently of backoff.
    let checks_at = |timeout| {
        let checks = std::cell::Cell::new(0);
        let waiter = Deadline {
            at: Instant::now() + Duration::from_millis(timeout),
            cancelled: &|| {
                checks.set(checks.get() + 1);
                false
            },
            cancellation_fd: None,
        };
        assert!(matches!(waiter.lock(&path), Err(e) if e.contains("OIDC_LOGIN_TIMEOUT")));
        checks.get()
    };
    let short = checks_at(600);
    let long = checks_at(1200);
    assert!(
        long < short + 15,
        "Extending the contention window by 600ms must not add 50 Hz polling: {short} -> {long}"
    );
    for timeout in [600, 1200] {
        let value = result(&dir.0, worker(&dir.0, &provider.config(), None, timeout));
        assert!(value["error"]
            .as_str()
            .unwrap()
            .contains("OIDC_LOGIN_TIMEOUT"));
    }
    let process = worker(&dir.0, &provider.config(), None, 3000);
    std::os::unix::net::UnixDatagram::unbound()
        .unwrap()
        .send_to(b"x", dir.0.join("cancel.sock"))
        .unwrap();
    let value = result(&dir.0, process);
    assert!(value["error"].as_str().unwrap().contains("cancelled"));
    assert_eq!(provider.state.lock().unwrap().authorization_requests, 0);
    drop(lock);
}
#[test]
fn queued_fixed_port_cancellation_opens_no_browser() {
    let dir = Temp::new();
    let provider = Provider::new();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let deadline = Deadline {
        cancellation_fd: None,
        at: Instant::now() + LOGIN_TIMEOUT,
        cancelled: &|| false,
    };
    let parent = if cfg!(debug_assertions) {
        &dir.0
    } else {
        Path::new("/tmp")
    };
    let lock_path = callback_lock_path(parent, port);
    let _lock = deadline.lock(&lock_path).unwrap();
    let mut config = provider.config();
    config["redirectPort"] = json!(port);
    let process = worker(&dir.0, &config, None, 3000);
    // Cancel while the callback-port owner still holds the lock.
    std::thread::sleep(Duration::from_millis(100));
    std::os::unix::net::UnixDatagram::unbound()
        .unwrap()
        .send_to(b"x", dir.0.join("cancel.sock"))
        .unwrap();
    let value = result(&dir.0, process);
    assert!(value["error"].as_str().unwrap().contains("cancelled"));
    assert_eq!(provider.state.lock().unwrap().authorization_requests, 0);
    assert!(!dir.0.join("browser.py.pid").exists());
    assert!(!cache_path(&dir.0, "work").unwrap().exists());
}
#[test]
fn cancellation_kills_and_reaps_the_owned_opener() {
    let dir = Temp::new();
    let provider = Provider::new();
    let mut config = provider.config();
    config["test_browser_wait"] = json!(true);
    let process = worker(&dir.0, &config, None, 3000);
    let began = Instant::now();
    let pid_path = dir.0.join("browser.py.pid");
    let pid: libc::pid_t = loop {
        if let Some(pid) = fs::read_to_string(&pid_path)
            .ok()
            .and_then(|pid| pid.parse().ok())
        {
            break pid;
        }
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "browser did not start"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    std::os::unix::net::UnixDatagram::unbound()
        .unwrap()
        .send_to(b"x", dir.0.join("cancel.sock"))
        .unwrap();
    let value = result(&dir.0, process);
    assert!(value["error"].as_str().unwrap().contains("cancelled"));
    // SAFETY: signal zero only inspects the known test-owned opener PID.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert!(!cache_path(&dir.0, "work").unwrap().exists());
}
#[test]
fn fixed_port_serializes_independent_state_directories() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let a = Temp::new();
    let b = Temp::new();
    let first = Provider::new();
    let second = Provider::new();
    let mut one = first.config();
    one["redirectPort"] = json!(port);
    let mut two = second.config();
    two["redirectPort"] = json!(port);
    let (arrived, exchange) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    first.state.lock().unwrap().token_gate = Some((arrived, gate));
    let one_process = worker(&a.0, &one, None, 10_000);
    exchange.recv_timeout(Duration::from_secs(4)).unwrap();

    // The owner has already closed its callback listener. Prove a second login
    // can bind now, so a bind collision cannot be mistaken for serialization.
    drop(TcpListener::bind(("127.0.0.1", port)).unwrap());
    let queued = result(&b.0, worker_with_lock_dir(&b.0, &a.0, &two, None, 800));
    assert!(
        queued["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("OIDC_LOGIN_TIMEOUT:")),
        "{queued}"
    );
    assert_eq!(second.state.lock().unwrap().authorization_requests, 0);
    assert!(!b.0.join("browser.py.pid").exists());
    assert!(!cache_path(&b.0, "work").unwrap().exists());

    release.send(()).unwrap();
    let one = result(&a.0, one_process);
    let two = result(&b.0, worker_with_lock_dir(&b.0, &a.0, &two, None, 4000));
    assert!(one.get("error").is_none(), "{one}");
    assert!(two.get("error").is_none(), "{two}");
    assert_eq!(first.state.lock().unwrap().authorization_requests, 1);
    assert_eq!(second.state.lock().unwrap().authorization_requests, 1);
}
