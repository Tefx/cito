//! Standalone Hub command, options and shutdown signals.
use super::*;
use crate::core::cli::{unknown_flag, write_stdout};

static HUB_STOP: AtomicBool = AtomicBool::new(false);
static SIGNAL_WRITE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
extern "C" fn hub_signal(_: libc::c_int) {
    HUB_STOP.store(true, Ordering::SeqCst);
    let fd = SIGNAL_WRITE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: writing one byte to a live nonblocking self-pipe is async-signal-safe.
        unsafe {
            libc::write(fd, b"s".as_ptr().cast(), 1);
        }
    }
}
fn cli_setting(flag: &str) -> &str {
    match flag {
        "--name" => "CITO_HUB_NAME",
        "--auth" => "CITO_AUTH_MODE",
        "--port" => "CITO_HUB_PORT",
        "--bind" => "CITO_HUB_BIND",
        "--token" => "CITO_HUB_TOKEN",
        "--issuer" => "CITO_OIDC_ISSUER",
        "--public-url" => "CITO_HUB_PUBLIC_URL",
        "--client-id" => "CITO_OIDC_CLIENT_ID",
        "--redirect-port" => "CITO_OIDC_REDIRECT_PORT",
        "--required-role" => "CITO_OIDC_REQUIRED_ROLE",
        "--data-dir" => "CITO_HUB_DATA_DIR",
        _ => flag,
    }
}
pub(super) fn cli_options(args: &[String]) -> Result<HashMap<String, String>, String> {
    let mut opts = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let key = arg.split_once('=').map(|(key, _)| key).unwrap_or(arg);
        let setting = cli_setting(key);
        if setting == key {
            return Err(if arg.starts_with('-') {
                unknown_flag(arg)
            } else {
                format!("Unexpected argument: {arg}")
            });
        }
        let value = crate::core::cli_value::read(args, &mut i, key, true)
            .map_err(|_| format!("Missing value for {key} ({setting})"))?
            .to_owned();
        if value.trim().is_empty() {
            return Err(format!(
                "INVALID_INPUT: {key} ({setting}) must not be empty"
            ));
        }
        opts.insert(setting.into(), value);
        i += 1;
    }
    Ok(opts)
}
pub(in crate::core) const USAGE: &str =
    "Usage: cito hub [--name <name>] [--bind <ip>] [--port <port>] [--data-dir <path>]
                [--auth none|token|oidc] [--token <token>]
                [--issuer <url>] [--client-id <id>] [--redirect-port <port>] [--required-role <role>]
                [--public-url <https-url>]
       cito hub healthcheck [--port <port>] [--host <host>]
       cito hub push add --principal <id> --url <https-url> [--session <id>] [--profile StandardMcpEvent|BearerJson]
                         [--no-challenge] [--ttl-ms <ms>] [--data-dir <path>] [--auth token|oidc]
       cito hub push list [--data-dir <path>]
       cito hub push remove --id <id> [--data-dir <path>]
Set CITO_PUSH_ALLOWED_HOSTS to comma-separated exact destination hosts (default: disabled).
CITO_PUSH_SELF_SERVICE_HOSTS opts in exact hosts from that list for authenticated remote events/subscribe with BearerJson or verify: false.
StandardMcpEvent (default) always requires CITO_PUSH_SIGNING_SECRET. BearerJson always requires CITO_PUSH_BEARER_TOKEN
and requires CITO_PUSH_SIGNING_SECRET unless --no-challenge is set. This flag skips only the verification POST.
Set CITO_HUB_PUBLIC_URL for remote MCP; CITO_OIDC_MCP_AUDIENCES optionally adds comma-separated access-token audiences.
Run a standalone Hub. By default, use port 4291 and bind unauthenticated Hubs to loopback.";

pub fn run_hub_cli(args: &[String]) {
    if let Err(err) = hub_cli(args) {
        eprintln!("cito hub: {err}");
        std::process::exit(1);
    }
}
fn cli_env(key: &str) -> Result<Option<String>, String> {
    match std::env::var(key) {
        Ok(raw) => Ok(Some(raw.trim().to_owned())),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("INVALID_INPUT: Invalid {key}")),
    }
}
fn healthcheck(args: &[String]) -> Result<(), String> {
    let mut host = "127.0.0.1";
    let mut port = None;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let flag = arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag);
        match flag {
            "--host" => host = crate::core::cli_value::read(args, &mut i, flag, true)?,
            "--port" => port = Some(crate::core::cli_value::read(args, &mut i, flag, true)?),
            _ if arg.starts_with('-') => return Err(unknown_flag(arg)),
            _ => return Err(format!("Unknown healthcheck option: {flag}")),
        }
        i += 1;
    }
    let port = match port {
        Some(port) => port.to_owned(),
        None => cli_env("CITO_HUB_PORT")?.unwrap_or_else(|| "4291".into()),
    };
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|&port| port != 0)
        .ok_or("Healthcheck port must be an integer in 1..65535")?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let host = if host.contains(':') {
        format!(
            "[{}]",
            host.parse::<std::net::Ipv6Addr>()
                .map_err(|_| "Invalid IPv6 host")?
        )
    } else {
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return Err("Invalid healthcheck host".into());
        }
        host.to_owned()
    };
    use crate::core::http_client::{http_request, HttpDeadline, HTTP_TLS};
    let url = url::Url::parse(&format!("http://{host}:{port}/health"))
        .map_err(|_| "Invalid healthcheck host")?;
    let deadline = HttpDeadline::uncancelled(std::time::Instant::now() + Duration::from_secs(3));
    let response = http_request(&url, "GET", &[], None, deadline, &HTTP_TLS)
        .map_err(|_| "Healthcheck request failed")?;
    if response.status != 200 {
        return Err("Healthcheck expected HTTP 200".into());
    }
    let body = response
        .read_body(65_536)
        .map_err(|_| "Healthcheck response could not be read")?;
    if !serde_json::from_slice::<Value>(&body).is_ok_and(|body| body["ok"] == true) {
        return Err("Healthcheck response did not report ok: true".into());
    }
    Ok(())
}

fn hub_cli(args: &[String]) -> Result<(), String> {
    if args.first().is_some_and(|arg| arg == "healthcheck") {
        return healthcheck(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "push") {
        let receipt = event_push::admin_cli(
            &args[1..],
            cli_env,
            crate::core::http_client::EgressClient::default(),
        )?;
        return write_stdout(format_args!("{receipt}\n"));
    }
    let opts = cli_options(args)?;
    crate::core::plugins::env_path("CITO_PLUGIN_DIR")?;
    let value = |env: &str| opts.get(env).cloned().or_else(|| env_value(env));
    // Unlike optional hints, explicit admission settings must not disappear on blank or invalid UTF-8.
    let policy = |key: &str| -> Result<Option<String>, String> {
        if let Some(value) = opts.get(key) {
            return Ok(Some(value.clone()));
        }
        cli_env(key)
    };
    let mode = policy("CITO_AUTH_MODE")?.unwrap_or_else(|| "none".into());
    let port = value("CITO_HUB_PORT")
        .unwrap_or_else(|| "4291".into())
        .parse::<u16>()
        .map_err(|_| "CITO_HUB_PORT must be an integer in 0..65535")?;
    let bind = value("CITO_HUB_BIND").unwrap_or_else(|| {
        if mode == "none" {
            "127.0.0.1".into()
        } else {
            "0.0.0.0".into()
        }
    });
    let bind = bind
        .parse::<std::net::IpAddr>()
        .map_err(|_| "CITO_HUB_BIND must be an IP address")?;
    let mut auth = HubAuth::new(
        &mode,
        value("CITO_HUB_TOKEN"),
        value("CITO_OIDC_ISSUER"),
        value("CITO_OIDC_CLIENT_ID"),
    )?;
    auth.set_required_roles(policy("CITO_OIDC_REQUIRED_ROLE")?.as_deref())?;
    let public_url = policy("CITO_HUB_PUBLIC_URL")?;
    auth.set_mcp_config(
        public_url.as_deref(),
        policy("CITO_OIDC_MCP_AUDIENCES")?.as_deref(),
    )?;
    auth.advertise_name(value("CITO_HUB_NAME").as_deref())?;
    auth.redirect_port = crate::core::primitives::parse_redirect_port(
        policy("CITO_OIDC_REDIRECT_PORT")?.as_deref(),
    )?;
    let raw = policy("CITO_HUB_DATA_DIR")?.unwrap_or_else(|| "~/.cito/hub".into());
    let data_dir = crate::core::plugins::expand_home_dir(&raw, "CITO_HUB_DATA_DIR", None)?;
    // Engine open starts supervision, so reserve both exclusive resources first.
    let _lock = crate::support::FileLock::try_acquire_exclusive(&data_dir.join("hub.lock"))?
        .ok_or("Hub data directory is already in use")?;
    let auth = Arc::new(auth);
    let listener = PreparedHubServer::prepare((bind, port).into(), auth.clone(), None)?;
    let engine = HubEngine::open_named(&data_dir, &mode, true, auth.advertised_name())?;
    let server = listener.start(&engine);
    eprintln!("cito hub: ready on http://{} (auth={mode})", server.address);
    let url = if let Some(public_url) = public_url {
        public_url
    } else if server.address.ip().is_unspecified() {
        format!("http://<host>:{}", server.port())
    } else {
        format!("http://{}", server.address)
    };
    let join = if mode == "token" {
        format!("cito setup --url {url} --auth token --token <token>")
    } else {
        format!("cito setup --url {url}")
    };
    eprintln!("cito hub: join with: {join}");
    // The listener and signal handler share the same level-triggered shutdown wake.
    SIGNAL_WRITE.store(server.wake.write_fd(), Ordering::SeqCst);
    // SAFETY: sigaction receives initialized pointers; the handler only stores
    // an atomic and writes to the server's nonblocking wake descriptor.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = hub_signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
    let result = server.wait_for_stop(&HUB_STOP);
    SIGNAL_WRITE.store(-1, Ordering::SeqCst);
    engine.shutdown_before(|| server.shutdown());
    result
}

#[cfg(test)]
#[test]
fn standalone_contention_never_opens_the_database() {
    let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let run = || {
        hub_cli(&[
            "--data-dir".into(),
            dir.display().to_string(),
            "--auth".into(),
            "none".into(),
            "--bind".into(),
            address.ip().to_string(),
            "--port".into(),
            address.port().to_string(),
        ])
    };
    let lock = crate::support::FileLock::acquire(&dir.join("hub.lock")).unwrap();
    assert!(run().unwrap_err().contains("already in use"));
    drop(lock);
    assert!(run().unwrap_err().contains("Cannot bind"));
    assert!(!dir.join("hub.sqlite").exists());
    assert!(
        crate::support::FileLock::try_acquire_exclusive(&dir.join("hub.lock"))
            .unwrap()
            .is_some()
    );
}
