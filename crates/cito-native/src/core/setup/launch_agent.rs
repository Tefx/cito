#[cfg(target_os = "macos")]
use super::{
    publication::{publish_login_item, LoginItemUpdate},
    staging::ensure_cli_shims_native,
};
#[cfg(target_os = "macos")]
use crate::plugins::{stable_path, LoadedPlugins};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::{env, fs};

pub fn launch_agent_plist_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join("Library")
        .join("LaunchAgents")
        .join("com.tefx.cito.daemon.plist")
}

#[cfg(target_os = "macos")]
pub(super) fn enabled(state: &Path, config: &Path, home: &Path) -> bool {
    profile_agent(state, config, home).is_ok_and(|agent| agent.previous.is_some())
}

#[cfg(target_os = "macos")]
struct Agent {
    path: PathBuf,
    label: String,
    previous: Option<Vec<u8>>,
}

// Retain an existing profile's legacy label. A second profile must use a distinct
// label as well as a distinct filename, and must keep it if the first is removed.
#[cfg(target_os = "macos")]
fn profile_agent(state: &Path, config: &Path, home: &Path) -> Result<Agent, String> {
    use sha2::{Digest, Sha256};
    let base = launch_agent_plist_path(home);
    let state = crate::support::profile_target(state, |_| {})?;
    let config = crate::support::profile_target(config, |_| {})?;
    let hash = Sha256::new()
        .chain_update(state.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(config.as_os_str().as_encoded_bytes())
        .finalize();
    let legacy = "com.tefx.cito.daemon";
    let scoped = format!("{legacy}.{hash:x}");
    let mut vacant = None;
    for label in [scoped.as_str(), legacy] {
        let path = base.with_file_name(format!("{label}.plist"));
        if path.is_symlink()
            || path.parent().is_some_and(Path::is_symlink)
            || home.join("Library").is_symlink()
        {
            return Err(format!(
                "LaunchAgent path cannot be a symlink: {}",
                path.display()
            ));
        }
        let previous = crate::support::read_optional_bytes(&path)?;
        let agent = Agent {
            path,
            label: label.into(),
            previous,
        };
        if agent.previous.is_none() {
            vacant = Some(agent);
            continue;
        }
        let output = std::process::Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&agent.path)
            .output()
            .map_err(|e| e.to_string())?;
        let data: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|_| "Invalid LaunchAgent plist")?;
        let vars = &data["EnvironmentVariables"];
        let owner = Path::new(
            vars["CITO_STATE_DIR"]
                .as_str()
                .ok_or("Missing LaunchAgent profile")?,
        );
        let saved = vars["CITO_CONFIG_PATH"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| owner.join("config.json"));
        if data["Label"] != label || data["RunAtLoad"] != true {
            return Err("Unrecognized LaunchAgent plist".into());
        }
        if crate::support::profile_target(owner, |_| {})? == state
            && crate::support::profile_target(&saved, |_| {})? == config
        {
            return Ok(agent);
        }
        if label != legacy {
            return Err("LaunchAgent belongs to another profile".into());
        }
    }
    vacant.ok_or_else(|| "No available LaunchAgent label".into())
}

#[cfg(target_os = "macos")]
pub(super) fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "macos")]
pub(super) fn change_after<T>(
    enabled: bool,
    state: &Path,
    config: &Path,
    home: &Path,
    plugins: &LoadedPlugins,
    commit: impl FnOnce() -> Result<T, String>,
) -> Result<(T, Result<LoginItemUpdate, String>), String> {
    let base = launch_agent_plist_path(home);
    let parent = base.parent().unwrap();
    if home.join("Library").is_symlink() || parent.is_symlink() {
        return Err("LaunchAgent path cannot be a symlink".into());
    }
    if enabled {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let _lock = parent
        .is_dir()
        .then(|| super::publication::lock_destination(parent))
        .transpose()?;
    let agent = profile_agent(state, config, home)?;
    let rendered = enabled
        .then(|| render(state, config, home, plugins, &agent.label))
        .transpose()?;
    let next = rendered.as_deref().map(str::as_bytes);
    let committed = commit()?;
    let changed = agent.previous.as_deref() != next;
    let update = (|| {
        if changed || next.is_some() {
            publish_login_item(&agent.path, next)?;
        }
        if enabled {
            verify_job(&agent, home, changed)?;
        }
        // Removing the plist prevents future login launches without killing a
        // running daemon (which may itself be handling this preference change).
        Ok(())
    })();
    Ok((
        committed,
        update.map(|()| LoginItemUpdate {
            path: agent.path,
            changed,
        }),
    ))
}

#[cfg(target_os = "macos")]
fn verify_job(agent: &Agent, home: &Path, changed: bool) -> Result<(), String> {
    use std::{
        process::{Command, Stdio},
        time::Duration,
    };
    let run = |program: &str, args: &[&std::ffi::OsStr]| {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::support::run_piped_command(command, None, Duration::from_secs(2), [8192, 4096], None)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("{program} did not finish"))
    };
    // HOME is configurable; launchctl addresses the real account's GUI domain.
    // Never bootstrap a plist from a sandbox or alternate home into that domain.
    let account = run("/usr/bin/id", &["-P".as_ref()])?;
    let record = std::str::from_utf8(&account.stdout).map_err(|_| "Invalid account record")?;
    let mut fields = record.trim_end_matches('\n').split(':');
    let uid = fields.nth(2).filter(|s| s.parse::<u32>().is_ok());
    let account_home = fields.nth(5).map(Path::new);
    let (Some(uid), Some(account_home)) = (uid, account_home.filter(|_| account.status.success()))
    else {
        return Err("Cannot resolve the LaunchAgent account".into());
    };
    if crate::support::profile_target(home, |_| {})?
        != crate::support::profile_target(account_home, |_| {})?
    {
        return Ok(());
    }
    let domain = format!("gui/{uid}");
    let service = format!("{domain}/{}", agent.label);
    let print = || run("/bin/launchctl", &["print".as_ref(), service.as_ref()]);
    let loaded = |output: &[u8]| {
        let expected = crate::support::profile_target(&agent.path, |_| {})?;
        let path = String::from_utf8_lossy(output)
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("path = ").map(PathBuf::from));
        if let Some(path) = path {
            if crate::support::profile_target(&path, |_| {})? == expected {
                return Ok(());
            }
        }
        Err(format!(
            "LaunchAgent {} was not loaded from its published plist",
            agent.label
        ))
    };
    let current = print()?;
    if current.status.success() {
        loaded(&current.stdout)?;
        if changed {
            eprintln!("cito setup: LaunchAgent updated on disk; the loaded job will pick up changes at next login.");
        }
        return Ok(());
    }
    let bootstrap = run(
        "/bin/launchctl",
        &[
            "bootstrap".as_ref(),
            domain.as_ref(),
            agent.path.as_os_str(),
        ],
    )?;
    let current = print()?;
    if !current.status.success() {
        return Err(format!(
            "Cannot load LaunchAgent {}: {}",
            agent.label,
            String::from_utf8_lossy(&bootstrap.stderr).trim()
        ));
    }
    loaded(&current.stdout)
}

#[cfg(target_os = "macos")]
fn render(
    state_dir: &Path,
    config_path: &Path,
    home_dir: &Path,
    plugins: &LoadedPlugins,
    label: &str,
) -> Result<String, String> {
    ensure_cli_shims_native(state_dir, plugins)?;
    let bin_dir = state_dir.join("bin");
    let cito_bin = bin_dir.join("cito");
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let native = stable_path(&exe);
    // Resolve the registered outer application when the installation backing the shim has moved.
    let launch = r#"unset CITO_UI_BINARY CITO_BUILTIN_PLUGINS_DIR
if [ -x "$1" ] && [ -x "$2" ]; then exec "$1" daemon; fi
app=$(/usr/bin/osascript -l JavaScript -e 'ObjC.import("AppKit"); const url = $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier("one.tefx.cito"); ObjC.unwrap(url.path);') || exit 1
[ -n "$app" ] && [ -x "$app/Contents/MacOS/Cito" ] || exit 1
exec "$app/Contents/MacOS/Cito" daemon"#;
    let path_val = format!(
        "{}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        bin_dir.display()
    );
    let mut extra_env = String::new();
    let mut append_env = |key, value: &str| {
        extra_env.push_str(&format!(
            "<key>{key}</key><string>{}</string>",
            escape_xml(value)
        ));
    };
    if config_path != state_dir.join("config.json") {
        append_env("CITO_CONFIG_PATH", &config_path.to_string_lossy());
    }
    if let Some(port) = super::login_item::daemon_port_override()? {
        append_env("CITO_DAEMON_PORT", &port.to_string());
    }
    if let Some(pi_home) = super::login_item::pi_home_override(home_dir)? {
        append_env(
            "CITO_PI_HOME",
            pi_home.to_str().ok_or("CITO_PI_HOME must be UTF-8")?,
        );
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key>\n\
           <string>{label}</string>\n\
           <key>AssociatedBundleIdentifiers</key>\n\
           <array><string>one.tefx.cito</string></array>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>/bin/sh</string>\n\
             <string>-c</string>\n\
             <string>{}</string>\n\
             <string>cito-login</string>\n\
             <string>{}</string>\n\
             <string>{}</string>\n\
           </array>\n\
           <key>RunAtLoad</key>\n\
           <true/>\n\
           <key>KeepAlive</key>\n\
           <false/>\n\
           <key>EnvironmentVariables</key>\n\
           <dict>\n\
             <key>HOME</key>\n\
             <string>{}</string>\n\
             <key>PATH</key>\n\
             <string>{}</string>\n\
             <key>CITO_STATE_DIR</key>\n\
             <string>{}</string>\n\
             {extra_env}\n\
           </dict>\n\
         </dict>\n\
         </plist>\n",
        escape_xml(launch),
        escape_xml(&cito_bin.to_string_lossy()),
        escape_xml(&native.to_string_lossy()),
        escape_xml(&home_dir.to_string_lossy()),
        escape_xml(&path_val),
        escape_xml(&state_dir.to_string_lossy()),
    );
    Ok(xml)
}
