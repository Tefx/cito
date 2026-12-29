//! Black-box checks for the standalone Hub command.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn hub() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cito-native"));
    command.env_clear().arg("hub");
    command
}

fn request_line(stream: &TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = BufReader::new(stream);
    let mut line = String::new();
    request.read_line(&mut line).unwrap();
    let first = line.clone();
    loop {
        line.clear();
        assert_ne!(request.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            return first;
        }
    }
}

fn with_http_peer(
    listener: TcpListener,
    respond: impl FnOnce(TcpStream) + Send,
    probe: impl FnOnce(SocketAddr),
) {
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        assert_eq!(request_line(&stream), "GET /health HTTP/1.1\r\n");
                        respond(stream);
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < until, "Healthcheck did not connect");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("Healthcheck peer could not accept: {err}"),
                }
            }
        });
        probe(addr);
    });
}

fn reply(mut stream: TcpStream, status: u16, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn healthcheck_requires_http_200_and_true_json_health() {
    for (status, body, healthy) in [
        (200, r#"{"ok":true,"pid":123}"#, true),
        (200, "not JSON", false),
        (200, r#"{"ok":false}"#, false),
        (200, r#"{"ok":"true"}"#, false),
        (503, r#"{"ok":true}"#, false),
    ] {
        with_http_peer(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            |stream| reply(stream, status, body),
            |addr| {
                let out = hub()
                    .arg("healthcheck")
                    .env("CITO_HUB_PORT", addr.port().to_string())
                    .output()
                    .unwrap();
                assert_eq!(out.status.success(), healthy, "{status} {body}: {out:?}");
            },
        );
    }
}

#[test]
fn healthcheck_accepts_bracketed_and_bare_ipv6_hosts() {
    for host in ["::1", "[::1]"] {
        with_http_peer(
            TcpListener::bind("[::1]:0").unwrap(),
            |stream| reply(stream, 200, r#"{"ok":true}"#),
            |addr| {
                let out = hub()
                    .args([
                        "healthcheck",
                        "--host",
                        host,
                        "--port",
                        &addr.port().to_string(),
                    ])
                    .env("CITO_HUB_PORT", "invalid")
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{out:?}");
            },
        );
    }
}

#[test]
fn healthcheck_fails_on_connection_failure_and_a_stalled_body() {
    let refused = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = refused.local_addr().unwrap().port();
    drop(refused);
    assert!(!hub()
        .args(["healthcheck", "--port", &port.to_string()])
        .output()
        .unwrap()
        .status
        .success());
    with_http_peer(
        TcpListener::bind("127.0.0.1:0").unwrap(),
        |mut stream| {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{")
                .unwrap();
            assert_eq!(
                stream.read(&mut [0]).unwrap(),
                0,
                "Healthcheck should close its socket on timeout"
            );
        },
        |addr| {
            let start = Instant::now();
            let out = hub()
                .args(["healthcheck", "--port", &addr.port().to_string()])
                .output()
                .unwrap();
            assert!(!out.status.success(), "{out:?}");
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "{:?}",
                start.elapsed()
            );
        },
    );
}

#[test]
fn startup_uses_the_public_base_url_without_logging_the_token() {
    struct Server(Child, std::path::PathBuf);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    let dir = std::env::temp_dir().join(format!("cito-hub-cli-{}", std::process::id()));
    let secret = "test-only-sensitive-token";
    let url = "https://hub.example.com/cito";
    let child = hub()
        .env("HOME", &dir)
        .env("CITO_PLUGIN_DIR", dir.join("plugins"))
        .env("CITO_HUB_PUBLIC_URL", url)
        .env("CITO_HUB_TOKEN", secret)
        .args([
            "--auth",
            "token",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--data-dir",
        ])
        .arg(dir.join("data"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Server(child, dir);
    let stderr = server.0.stderr.take().unwrap();
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        scope.spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() != 0 {
                if tx.send(std::mem::take(&mut line)).is_err() {
                    break;
                }
            }
        });
        let result = (|| {
            let mut log = String::new();
            let until = Instant::now() + Duration::from_secs(5);
            while let Ok(line) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                log.push_str(&line);
                if line.contains("join with:") {
                    return Ok(log);
                }
            }
            Err(log)
        })();
        server.0.kill().unwrap();
        let log = result.expect("Hub did not print a join hint");
        assert!(
            log.contains(&format!(
                "join with: cito setup --url {url} --auth token --token <token>"
            )),
            "{log}"
        );
        assert!(!log.contains(secret), "{log}");
    });
}
