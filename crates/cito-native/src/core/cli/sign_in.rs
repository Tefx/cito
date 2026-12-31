use super::{
    args::{read_value, unknown_flag},
    terminal::{switch_account_hint, terminal_text, write_stdout},
};
use crate::core::{control_client::control_request_for, presentation::presentation_error};
use crate::plugins::{ensure_daemon, NativeConfig};
use serde_json::{json, Value};
use std::{io::IsTerminal, time::Duration};

#[derive(Debug, Default, PartialEq, Eq)]
struct LoginOptions {
    hub: Option<String>,
    switch_account: bool,
    headless: bool,
}

fn parse_login(args: &[String]) -> Result<LoginOptions, String> {
    let mut options = LoginOptions::default();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "--hub" if options.hub.is_none() => {
                let hub = read_value(args, &mut i, "--hub")?;
                if !crate::core::primitives::valid_saved_hub_name(&hub) {
                    return Err("Invalid Hub name".into());
                }
                options.hub = Some(hub);
            }
            "--switch-account" if !options.switch_account => options.switch_account = true,
            "--headless" if !options.headless => options.headless = true,
            _ if arg.starts_with('-')
                && !matches!(
                    arg.split('=').next(),
                    Some("--hub" | "--switch-account" | "--headless")
                ) =>
            {
                return Err(format!("Invalid login option. {}", unknown_flag(arg)));
            }
            _ => return Err("Invalid login option. Run cito login --help.".into()),
        }
        i += 1;
    }
    Ok(options)
}

fn headless_login(explicit: bool, linux: bool, is_set: impl Fn(&str) -> bool) -> bool {
    explicit
        || linux
            && !["DISPLAY", "WAYLAND_DISPLAY", "CITO_BROWSER_BIN"]
                .into_iter()
                .any(is_set)
}

// Allow the daemon's authenticated Hub probe after the callback and exchange.
const LOGIN_REQUEST_TIMEOUT: Duration =
    crate::core::login::HEADLESS_LOGIN_TIMEOUT.saturating_add(Duration::from_secs(15));

pub fn run_login(args: &[String]) -> Result<(), String> {
    let options = parse_login(args)?;
    let headless = headless_login(options.headless, cfg!(target_os = "linux"), |key| {
        std::env::var_os(key).is_some()
    });
    let config = crate::plugins::load_native_config_only()?;
    let hub = options.hub.as_deref().unwrap_or(&config.default_hub);
    ensure_daemon(&config)?;
    let session = crate::support::try_random_hex(16)?;
    // The daemon owns the exchange in both modes. Request a session that never
    // launches a browser there; only this process knows the caller's display and opener.
    let action = json!({"op":"hub_action","hub":hub,
        "action":if options.switch_account { "switch_account" } else { "login" },
        "login_mode":"headless","session":session});
    // An older daemon can interpret these actions as enable-and-open-browser.
    // Confirm the login protocol before sending hub_action.
    let status = login_session_request(&config, hub, &session, "status", None).map_err(|_| {
        "Daemon does not support CLI sign-in. Restart it with the current cito binary."
    })?;
    if status["active"] != false {
        return Err("Daemon did not acknowledge the CLI sign-in protocol".into());
    }
    let receipt = run_login_session(&config, &action, &session, headless)?;
    let (lines, authorized) = login_outcome(&receipt, hub)?;
    write_stdout(format_args!("{lines}\n"))?;
    if let Some(warning) = receipt["warning"].as_str() {
        eprintln!(
            "cito login: {}",
            terminal_text(&presentation_error(warning))
        );
    }
    if authorized {
        Ok(())
    } else {
        Err("Hub access was not confirmed".into())
    }
}

fn login_outcome(receipt: &Value, hub: &str) -> Result<(String, bool), String> {
    if receipt["credential_saved"] != true || !receipt["daemon_adopted"].is_boolean() {
        return Err(
            "Daemon did not return a sign-in receipt. Check the daemon version and try again."
                .into(),
        );
    }
    let adopted = receipt["daemon_adopted"] == true;
    let authorization = receipt["hub_authorization"].as_str();
    let (status, authorized) = match (adopted, authorization) {
        (true, Some("authorized")) => ("Authorized".into(), true),
        (true, Some("role_denied")) => (
            format!(
                "Denied: account lacks the required Hub role. {}",
                switch_account_hint(hub)
            ),
            false,
        ),
        (true, Some("denied")) => ("Denied: Hub rejected the saved credential".into(), false),
        _ => ("Unconfirmed".into(), false),
    };
    Ok((
        format!(
            "Credential saved: Yes\nDaemon adopted: {}\nHub authorization: {status}",
            if adopted { "Yes" } else { "Unconfirmed" }
        ),
        authorized,
    ))
}

static LOGIN_INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn interrupt_login(_: libc::c_int) {
    LOGIN_INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

struct LoginInterrupt(Vec<(libc::c_int, libc::sigaction)>);

impl LoginInterrupt {
    fn install() -> Result<Self, String> {
        LOGIN_INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut guard = Self(Vec::new());
        // SAFETY: both sigaction buffers are initialized, live and exclusively borrowed.
        // The handler only sets a lock-free atomic flag; it never touches termios.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = interrupt_login as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
                let mut old = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut old) != 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                guard.0.push((signal, old));
            }
        }
        Ok(guard)
    }
}

impl Drop for LoginInterrupt {
    fn drop(&mut self) {
        for (signal, old) in &self.0 {
            // SAFETY: restore the captured action without a write-back buffer.
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
    }
}

struct HiddenInput<'a> {
    fd: std::os::fd::BorrowedFd<'a>,
    original: libc::termios,
    line: Vec<u8>,
}

impl<'a> HiddenInput<'a> {
    fn new(fd: std::os::fd::BorrowedFd<'a>) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        // SAFETY: fd stays live, and tcgetattr writes into a live termios buffer.
        let original = unsafe {
            let mut original = std::mem::zeroed();
            if libc::tcgetattr(fd.as_raw_fd(), &mut original) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            original
        };
        let guard = Self {
            fd,
            original,
            line: Vec::new(),
        };
        let mut hidden = original;
        // Canonical line discipline can silently truncate pasted URLs at a
        // platform-specific length. Assemble a bounded line in user space.
        hidden.c_lflag =
            (hidden.c_lflag | libc::ISIG) & !(libc::ICANON | libc::ECHO | libc::ECHONL);
        hidden.c_iflag = (hidden.c_iflag | libc::ICRNL) & !(libc::IGNCR | libc::INLCR);
        hidden.c_cc[libc::VMIN] = 0;
        hidden.c_cc[libc::VTIME] = 0;
        guard.set(&hidden)?;
        Ok(guard)
    }

    fn read(
        &mut self,
        mut paste: impl FnMut(Option<&str>) -> Result<bool, String>,
    ) -> Result<bool, String> {
        use crate::core::login::MAX_CALLBACK_URL;
        use std::os::fd::AsRawFd;
        let mut chunk = [0; 1024];
        // SAFETY: fd stays live and chunk is writable for its full length.
        // VMIN=VTIME=0 also prevents blocking if a signal flushes ready input.
        let n = unsafe { libc::read(self.fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
        if n < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error.to_string());
            }
            return Ok(false);
        }
        for &byte in &chunk[..n as usize] {
            if byte == b'\n' {
                let url = (self.line.len() <= MAX_CALLBACK_URL)
                    .then(|| std::str::from_utf8(&self.line).ok())
                    .flatten()
                    .map(str::trim);
                let done = paste(url)?;
                self.line.clear();
                if done {
                    return Ok(true);
                }
            } else if self.line.len() <= MAX_CALLBACK_URL {
                // Keep exactly one overflow byte as an invalid-line marker.
                self.line.push(byte);
            }
        }
        Ok(false)
    }

    fn set(&self, mode: &libc::termios) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        loop {
            // SAFETY: the descriptor and termios pointer are live for the call.
            if unsafe { libc::tcsetattr(self.fd.as_raw_fd(), libc::TCSAFLUSH, mode) } == 0 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

impl Drop for HiddenInput<'_> {
    fn drop(&mut self) {
        // Drop also discards partial input, so a shell cannot execute a pasted URL.
        let _ = self.set(&self.original);
    }
}

fn login_session_request(
    config: &NativeConfig,
    hub: &str,
    session: &str,
    action: &str,
    url: Option<&str>,
) -> Result<Value, String> {
    control_request_for(
        config,
        &json!({"op":"hub_login_session","action":action,
        "hub":hub,"session":session,"redirect_url":url}),
        Duration::from_secs(2),
    )
}

enum LoginProgress<'a> {
    WaitingForUrl,
    OpeningBrowser {
        browser: crate::core::login::BrowserGuard,
        url: url::Url,
        port: u64,
    },
    WaitingForCallback(Option<HiddenInput<'a>>),
    Confirming {
        _terminal: HiddenInput<'a>,
    },
    Cancelling(String),
    Draining(String),
}

fn run_login_session(
    config: &NativeConfig,
    action: &Value,
    session: &str,
    headless: bool,
) -> Result<Value, String> {
    use std::io::Write;
    use std::os::fd::{AsFd, AsRawFd};
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    let _interrupt = LoginInterrupt::install()?;
    let stdin = std::io::stdin();
    let manual = |url: &url::Url, port, opener_error: Option<&str>| {
        if let Some(error) = opener_error {
            eprintln!("cito login: {}", terminal_text(&presentation_error(error)));
        }
        let tty = stdin
            .is_terminal()
            .then(|| HiddenInput::new(stdin.as_fd()))
            .transpose()
            .map_err(|e| format!("Cannot disable terminal echo: {e}"))?;
        let mut out = std::io::stdout().lock();
        writeln!(out, "Open this authorization URL in your browser:\n{url}\n\nTo forward the callback, run on the browser host:\nssh -L {port}:127.0.0.1:{port} <host>")
            .map_err(|error| error.to_string())?;
        if tty.is_some() {
            writeln!(
                out,
                "Or paste the full redirect URL here and press Enter (input is hidden)."
            )
            .map_err(|error| error.to_string())?;
        }
        out.flush().map_err(|error| error.to_string())?;
        Ok::<_, String>(LoginProgress::WaitingForCallback(tty))
    };
    // Keep the original authenticated control request open for the final
    // receipt. Follow-ups only address its live daemon-owned callback session.
    std::thread::scope(|scope| {
        let (done, receipt) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                let result = control_request_for(config, action, LOGIN_REQUEST_TIMEOUT);
                let _ = done.send(result);
            })
            .map_err(|error| error.to_string())?;
        let control = |operation, url: Option<&str>| {
            login_session_request(
                config,
                crate::core::identity::string(action, "hub"),
                session,
                operation,
                url,
            )
        };
        let mut input = LoginProgress::WaitingForUrl;
        let result = loop {
            match receipt.try_recv() {
                Ok(result) => {
                    break result.map_err(|error| match input {
                        LoginProgress::Cancelling(reason) | LoginProgress::Draining(reason) => {
                            reason
                        }
                        _ => error,
                    })
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    break Err("Login request worker stopped".into())
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if LOGIN_INTERRUPTED.load(Ordering::Relaxed)
                && !matches!(
                    input,
                    LoginProgress::Cancelling(_) | LoginProgress::Draining(_)
                )
            {
                input = LoginProgress::Cancelling("Sign-in interrupted".into());
            }
            match &mut input {
                LoginProgress::Cancelling(reason) => {
                    if control("cancel", None).is_ok_and(|reply| reply["active"] == true) {
                        input = LoginProgress::Draining(std::mem::take(reason));
                    }
                }
                LoginProgress::WaitingForUrl => {
                    let start = (|| {
                        let status = control("status", None)?;
                        let Some(raw) = status["authorization_url"].as_str() else {
                            return Ok(LoginProgress::WaitingForUrl);
                        };
                        let port = status["redirect_port"]
                            .as_u64()
                            .filter(|port| (1..=65535).contains(port))
                            .ok_or("Daemon returned an invalid redirect port")?;
                        let url = url::Url::parse(raw)
                            .ok()
                            .filter(|url| {
                                matches!(url.scheme(), "http" | "https")
                                    && !raw.chars().any(char::is_control)
                            })
                            .ok_or("Daemon returned an invalid authorization URL")?;
                        if headless {
                            return manual(&url, port, None);
                        }
                        match crate::core::login::BrowserGuard::open(&url) {
                            Ok(browser) => Ok(LoginProgress::OpeningBrowser { browser, url, port }),
                            Err(error) => manual(&url, port, Some(&error)),
                        }
                    })();
                    input = start.unwrap_or_else(LoginProgress::Cancelling);
                }
                LoginProgress::OpeningBrowser { browser, url, port } => match browser.check() {
                    Ok(true) => input = LoginProgress::WaitingForCallback(None),
                    Ok(false) => {}
                    Err(error) => {
                        input = manual(url, *port, Some(&error))
                            .unwrap_or_else(LoginProgress::Cancelling)
                    }
                },
                _ => {}
            }
            let until = Instant::now() + Duration::from_millis(100);
            let mut fds = [libc::pollfd {
                fd: stdin.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let fds = if matches!(input, LoginProgress::WaitingForCallback(Some(_))) {
                &mut fds[..]
            } else {
                &mut []
            };
            match crate::support::poll_until(fds, Some(until)) {
                Err(error) => input = LoginProgress::Cancelling(error),
                Ok(true) if !LOGIN_INTERRUPTED.load(Ordering::Relaxed) => {
                    if let LoginProgress::WaitingForCallback(tty @ Some(_)) = &mut input {
                        if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                            *tty = None;
                            continue;
                        }
                        let Some(mut terminal) = tty.take() else {
                            continue;
                        };
                        let pasted = terminal.read(|url| {
                            if LOGIN_INTERRUPTED.load(Ordering::Relaxed) {
                                return Ok(true);
                            }
                            if let Some(url) = url {
                                let reply = control("paste", Some(url))?;
                                if reply["accepted"] == true || reply["active"] == false {
                                    return Ok(true);
                                }
                            }
                            eprintln!("That redirect URL did not match this sign-in. Try again or use the SSH tunnel.");
                            Ok(false)
                        });
                        match pasted {
                            Ok(true) => {
                                input = LoginProgress::Confirming {
                                    _terminal: terminal,
                                }
                            }
                            Ok(false) => *tty = Some(terminal),
                            Err(error) => input = LoginProgress::Cancelling(error),
                        }
                    }
                }
                _ => {}
            }
        };
        worker.join().map_err(|_| "Login request worker stopped")?;
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_cli_parses_options_and_selects_modes() {
        assert_eq!(parse_login(&[]).unwrap(), LoginOptions::default());
        assert_eq!(
            parse_login(&["--hub", "work", "--headless", "--switch-account"].map(str::to_owned))
                .unwrap(),
            LoginOptions {
                hub: Some("work".into()),
                headless: true,
                switch_account: true,
            }
        );
        for args in [
            vec!["--callback-url", "secret"],
            vec!["--callback-url=secret"],
            vec!["--hub"],
            vec!["--headless", "--headless"],
        ] {
            let error =
                parse_login(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).unwrap_err();
            assert!(!error.contains("secret"));
        }
        for linux in [false, true] {
            assert!(headless_login(true, linux, |_| true));
            assert_eq!(headless_login(false, linux, |_| false), linux);
            for set in ["DISPLAY", "WAYLAND_DISPLAY", "CITO_BROWSER_BIN"] {
                assert!(!headless_login(false, linux, |key| key == set));
            }
        }
    }

    #[test]
    fn login_cli_reports_only_the_stages_the_daemon_confirms() {
        for (adopted, status, expected, success) in [
            (false, "unconfirmed", "Unconfirmed", false),
            (true, "unconfirmed", "Unconfirmed", false),
            (true, "role_denied", "Denied: account lacks the required Hub role. Run cito login --hub work --switch-account.", false),
            (true, "denied", "Denied: Hub rejected the saved credential", false),
            (true, "authorized", "Authorized", true),
        ] {
            let (text, authorized) = login_outcome(&json!({"credential_saved":true,
                "daemon_adopted":adopted, "hub_authorization":status}), "work").unwrap();
            let adoption = if adopted { "Yes" } else { "Unconfirmed" };
            assert_eq!(text, format!("Credential saved: Yes\nDaemon adopted: {adoption}\nHub authorization: {expected}"));
            assert_eq!(authorized, success);
        }
        assert!(login_outcome(&json!({"ok":true,"authenticated":true}), "work").is_err());
    }
}
