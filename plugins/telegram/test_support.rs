use crate::support::now_ms;
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

pub(super) fn mock_request(listener: &TcpListener) -> (TcpStream, Value) {
    mock_method(listener, "sendMessage")
}

pub(super) fn mock_method(listener: &TcpListener, method: &str) -> (TcpStream, Value) {
    assert!(crate::support::poll_until(
        &mut [libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0
        }],
        Some(Instant::now() + Duration::from_secs(10)),
    )
    .unwrap());
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(
        line.starts_with(&format!("POST /bottesting/{method} ")),
        "{line}"
    );
    let mut length = None;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).unwrap();
    (reader.into_inner(), serde_json::from_slice(&body).unwrap())
}

pub(super) fn mock_reply(mut stream: TcpStream, status: &str, body: Value) {
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

pub(super) fn mock_config(listener: &TcpListener) -> Value {
    json!({"botToken":"testing","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())})
}

pub(super) fn mock_delivery(message: &str) -> Value {
    json!({"delivery_id":"test","principal_id":"alice","claim_until_ms":now_ms()+5_000,"config":{"chatId":"123"},"signal":{"signal_id":"signal","message":message}})
}

pub(super) fn assert_no_sends(listener: &TcpListener) {
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}
