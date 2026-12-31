//! Profile login-item inspection and config-commit ordering across platforms.
use super::publication::LoginItemUpdate;
use crate::plugins::{expand_home_dir, LoadedPlugins};
use std::env;
use std::path::{Path, PathBuf};

fn config_path(state: &Path, home: &Path) -> Result<PathBuf, String> {
    match env::var("CITO_CONFIG_PATH") {
        Ok(raw) => expand_home_dir(&raw, "CITO_CONFIG_PATH", Some(&home.to_string_lossy())),
        Err(_) => Ok(state.join("config.json")),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn daemon_port_override() -> Result<Option<u16>, String> {
    env::var("CITO_DAEMON_PORT")
        .ok()
        .filter(|port| !port.trim().is_empty())
        .as_deref()
        .map(|port| crate::support::resolve_daemon_port(Some(port), None))
        .transpose()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn pi_home_override(home: &Path) -> Result<Option<PathBuf>, String> {
    match env::var("CITO_PI_HOME") {
        Ok(raw) if !raw.trim().is_empty() => {
            expand_home_dir(&raw, "CITO_PI_HOME", Some(&home.to_string_lossy())).map(Some)
        }
        Ok(_) | Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(format!("Invalid CITO_PI_HOME: {error}")),
    }
}

#[cfg(target_os = "linux")]
fn user_unit(state: &Path, home: &Path) -> Result<super::systemd::UserUnit, String> {
    let xdg = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    super::systemd::UserUnit::new(state, home, xdg.as_deref())
}

pub fn inspect_launch_at_login(home_dir: &Path) -> bool {
    crate::plugins::state_dir_from_env().is_ok_and(|state| {
        config_path(&state, home_dir).is_ok_and(|config| inspect_profile(&state, &config, home_dir))
    })
}

pub(in crate::core) fn inspect_profile(state: &Path, config: &Path, home: &Path) -> bool {
    #[cfg(target_os = "macos")]
    return super::launch_agent::enabled(state, config, home);
    #[cfg(target_os = "linux")]
    {
        let _ = config; // A systemd unit belongs to the state directory, not a config spelling.
        user_unit(state, home).is_ok_and(|unit| unit.enabled())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (state, config, home);
        false
    }
}

pub fn set_launch_at_login(
    enabled: bool,
    state_dir: &Path,
    home_dir: &Path,
    plugins: &LoadedPlugins,
) -> Result<PathBuf, String> {
    let ((), update) = commit_login_item(
        enabled,
        state_dir,
        &config_path(state_dir, home_dir)?,
        home_dir,
        plugins,
        || Ok(()),
    )?;
    update.map(|update| update.path)
}

pub(super) fn remove_login_item(
    state: &Path,
    config: &Path,
    home: &Path,
    plugins: &LoadedPlugins,
) -> Result<Option<PathBuf>, String> {
    let ((), update) = commit_login_item(false, state, config, home, plugins, || Ok(()))?;
    update.map(|update| update.changed.then_some(update.path))
}

/// Called under the config lock. Preflight takes the login-item lock in that
/// order; a failed commit never touches the item. The nested result describes
/// publication after a successful config commit and must not mask that commit.
pub(in crate::core) fn commit_login_item<T>(
    enabled: bool,
    state: &Path,
    config: &Path,
    home: &Path,
    plugins: &LoadedPlugins,
    commit: impl FnOnce() -> Result<T, String>,
) -> Result<(T, Result<LoginItemUpdate, String>), String> {
    #[cfg(target_os = "macos")]
    return super::launch_agent::change_after(enabled, state, config, home, plugins, commit);
    #[cfg(target_os = "linux")]
    {
        let unit = user_unit(state, home)?;
        let contents = if enabled {
            let port = daemon_port_override()?;
            let pi_home = pi_home_override(home)?;
            let contents = unit.render(config, port, pi_home.as_deref())?;
            super::staging::ensure_cli_shims_native(state, plugins)?;
            Some(contents)
        } else {
            None
        };
        let (committed, update) = unit.change_after(contents.as_deref(), commit)?;
        if update
            .as_ref()
            .is_ok_and(|update| enabled || update.changed)
        {
            super::systemd::refresh_user_manager(&unit, enabled);
        }
        Ok((committed, update))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (state, config, home, plugins);
        if enabled {
            return Err("Login items are not supported on this platform; use `cito daemon`".into());
        }
        Ok((
            commit()?,
            Ok(LoginItemUpdate {
                path: PathBuf::new(),
                changed: false,
            }),
        ))
    }
}
