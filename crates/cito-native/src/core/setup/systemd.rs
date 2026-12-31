//! On-disk systemd user login items; the daemon does not depend on a user manager.
use super::publication::{publish_login_item, LoginItemUpdate};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::fs::{symlink, FileTypeExt},
    path::{Path, PathBuf},
};

const MANAGED: &str = "# Managed by Cito\n";
const WANTS: &str = "default.target.wants";

pub(super) struct UserUnit {
    pub(super) path: PathBuf,
    pub(super) link: PathBuf,
    state: PathBuf,
    default_state: bool,
}

impl UserUnit {
    pub(super) fn new(
        state: &Path,
        home: &Path,
        xdg_config: Option<&Path>,
    ) -> Result<Self, String> {
        let resolve = |path: &Path| crate::support::profile_target(path, |_| {});
        let state = resolve(state)?;
        let default_state = state == resolve(&home.join(".cito"))?;
        let name = if default_state {
            "cito-daemon.service".into()
        } else {
            let hash = Sha256::digest(state.as_os_str().as_encoded_bytes());
            format!("cito-daemon-{hash:x}.service")
        };
        let fallback = home.join(".config");
        let dir = resolve(xdg_config.filter(|p| p.is_absolute()).unwrap_or(&fallback))?
            .join("systemd/user");
        Ok(Self {
            path: dir.join(&name),
            link: dir.join(WANTS).join(name),
            state,
            default_state,
        })
    }

    pub(super) fn render(
        &self,
        config: &Path,
        port_override: Option<u16>,
        pi_home: Option<&Path>,
    ) -> Result<String, String> {
        let binary = word(self.state.join("bin/cito").as_os_str())?;
        let mut unit = format!(
            "{MANAGED}[Unit]\nDescription=Cito daemon\n\n[Service]\nExecStart={binary} daemon\nEnvironment=CITO_DISABLE_UI=1\n"
        );
        if !self.default_state {
            unit.push_str(&environment("CITO_STATE_DIR", self.state.as_os_str())?);
        }
        if config != self.state.join("config.json") {
            let config = std::path::absolute(config).map_err(|e| e.to_string())?;
            unit.push_str(&environment("CITO_CONFIG_PATH", config.as_os_str())?);
        }
        // A saved daemonPort is already loaded from config. Only carry the
        // independent process override (even if it overrides back to the default).
        if let Some(port) = port_override {
            unit.push_str(&format!("Environment=CITO_DAEMON_PORT={port}\n"));
        }
        if let Some(path) = pi_home {
            unit.push_str(&environment("CITO_PI_HOME", path.as_os_str())?);
        }
        unit.push_str("Restart=no\n\n[Install]\nWantedBy=default.target\n");
        Ok(unit)
    }

    fn relative_target(&self) -> PathBuf {
        Path::new("..").join(self.path.file_name().unwrap_or_default())
    }

    fn paths(&self) -> Result<(&Path, &Path), String> {
        let dir = self.path.parent().ok_or("Missing systemd user directory")?;
        let wants = self
            .link
            .parent()
            .ok_or("Missing systemd wants directory")?;
        if [dir.parent(), Some(dir), Some(wants)]
            .into_iter()
            .flatten()
            .any(Path::is_symlink)
        {
            return Err("Systemd user unit directories cannot be symlinks".into());
        }
        Ok((dir, wants))
    }

    fn inspect(&self) -> Result<(Option<Vec<u8>>, bool), String> {
        self.paths()?;
        let previous = match fs::symlink_metadata(&self.path) {
            Ok(meta) if meta.is_file() => {
                let bytes = fs::read(&self.path).map_err(|e| e.to_string())?;
                if !bytes.starts_with(MANAGED.as_bytes()) {
                    return Err(format!("Not a Cito user unit: {}", self.path.display()));
                }
                Some(bytes)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Ok(_) => return Err(format!("Not a regular user unit: {}", self.path.display())),
            Err(error) => return Err(error.to_string()),
        };
        let linked = match fs::read_link(&self.link) {
            Ok(target) if target == self.relative_target() || target == self.path => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            _ => return Err(format!("Not a Cito login link: {}", self.link.display())),
        };
        Ok((previous, linked))
    }

    pub(super) fn enabled(&self) -> bool {
        matches!(self.inspect(), Ok((Some(_), true)))
    }

    pub(super) fn change_after<T>(
        &self,
        contents: Option<&str>,
        commit: impl FnOnce() -> Result<T, String>,
    ) -> Result<(T, Result<LoginItemUpdate, String>), String> {
        let (dir, wants) = self.paths()?;
        if contents.is_some() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let _lock = dir
            .is_dir()
            .then(|| super::publication::lock_destination(dir))
            .transpose()?;
        let (previous, linked) = self.inspect()?;
        let result = commit()?;
        let apply = || {
            let next = contents.map(str::as_bytes);
            if let Some(contents) = next {
                fs::create_dir_all(wants).map_err(|e| e.to_string())?;
                if previous.as_deref() != next {
                    publish_login_item(&self.path, Some(contents))?;
                }
                if !linked {
                    if let Err(error) = symlink(self.relative_target(), &self.link) {
                        return Err(match publish_login_item(&self.path, previous.as_deref()) {
                            Ok(()) => error.to_string(),
                            Err(rollback) => {
                                format!("{error}; systemd unit rollback failed: {rollback}")
                            }
                        });
                    }
                }
            } else {
                if linked {
                    crate::core::update_work::if_present(fs::remove_file(&self.link))?;
                }
                if previous.is_some() {
                    publish_login_item(&self.path, None)?;
                }
            }
            Ok(LoginItemUpdate {
                path: self.path.clone(),
                changed: previous.as_deref() != next || linked != next.is_some(),
            })
        };
        Ok((result, apply()))
    }
}

// Systemd unquotes C escapes and expands percent specifiers. Do not let a
// profile path introduce a new directive, specifier, or argument.
fn word(value: &OsStr) -> Result<String, String> {
    let value = value
        .to_str()
        .ok_or("Systemd login item paths must be UTF-8")?;
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_.-=:@".contains(&b))
    {
        return Ok(value.into());
    }
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '%' => out.push_str("%%"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\0' => return Err("Systemd login item path contains a NUL".into()),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

fn environment(key: &str, value: &OsStr) -> Result<String, String> {
    let mut assignment = std::ffi::OsString::from(format!("{key}="));
    assignment.push(value);
    Ok(format!("Environment={}\n", word(&assignment)?))
}

pub(super) fn user_bus_available(runtime: Option<&Path>, address: Option<&OsStr>) -> bool {
    address.is_some_and(|a| !a.is_empty())
        || runtime.is_some_and(|dir| {
            [dir.join("bus"), dir.join("systemd/private")]
                .iter()
                .any(|path| fs::metadata(path).is_ok_and(|meta| meta.file_type().is_socket()))
        })
}

pub(super) fn refresh_advice(
    enabled: bool,
    user_bus_available: bool,
    euid: libc::uid_t,
    unit: &Path,
    mut run: impl FnMut(&str, &[&str]) -> Option<Vec<u8>>,
) -> impl Iterator<Item = &'static str> {
    let reloaded = user_bus_available
        && run(
            "systemctl",
            &["--user", "--no-ask-password", "daemon-reload"],
        )
        .is_some();
    let loaded = enabled
        && reloaded
        && unit
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| {
                run(
                    "systemctl",
                    &[
                        "--user",
                        "--no-ask-password",
                        "show",
                        "--property=LoadState",
                        "--property=FragmentPath",
                        "--",
                        name,
                    ],
                )
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .is_some_and(|out| {
                    out.lines().any(|line| line == "LoadState=loaded")
                        && out
                            .lines()
                            .filter_map(|line| line.strip_prefix("FragmentPath="))
                            .any(|path| Path::new(path) == unit)
                })
            });
    // loginctl queries logind on the system bus, independently of the user manager.
    let lingering = enabled
        && run(
            "loginctl",
            &[
                "--no-ask-password",
                "show-user",
                &euid.to_string(),
                "--property=Linger",
                "--value",
            ],
        )
        .is_some_and(|out| out.strip_suffix(b"\n").unwrap_or(&out) == b"yes");
    [
        (!reloaded).then_some("Login item updated on disk; the systemd user manager was not reloaded."),
        (enabled && reloaded && !loaded).then_some("Login item updated on disk; the systemd user manager did not load the published unit."),
        (enabled && !lingering).then_some(r#"Linger is unconfirmed. To start the user manager at boot without signing in, run: loginctl enable-linger "$USER""#),
    ].into_iter().flatten()
}

#[cfg(target_os = "linux")]
pub(super) fn refresh_user_manager(unit: &UserUnit, enabled: bool) {
    use std::{
        env,
        process::{Command, Stdio},
        time::Duration,
    };
    let runtime = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let address = env::var_os("DBUS_SESSION_BUS_ADDRESS");
    let bus = user_bus_available(runtime.as_deref(), address.as_deref());
    // SAFETY: geteuid takes no arguments and only reads the caller's effective UID.
    let euid = unsafe { libc::geteuid() };
    for advice in refresh_advice(enabled, bus, euid, &unit.path, |program, args| {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::support::run_piped_command(command, None, Duration::from_secs(1), [1024, 0], None)
            .ok()
            .flatten()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
    }) {
        eprintln!("cito setup: {advice}");
    }
}
