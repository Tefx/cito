use super::staging::ensure_cli_shims_native;
use crate::plugins::{expand_home_dir, stable_path, LoadedPlugins};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub fn launch_agent_plist_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join("Library")
        .join("LaunchAgents")
        .join("com.tefx.cito.daemon.plist")
}

pub fn inspect_launch_at_login(home_dir: &Path) -> bool {
    crate::plugins::state_dir_from_env().is_ok_and(|state| inspect_profile(&state, home_dir))
}

pub(super) fn inspect_profile(state: &Path, home: &Path) -> bool {
    profile_agent(state, home).is_ok_and(|agent| agent.previous.is_some())
}

struct Agent {
    path: PathBuf,
    label: String,
    previous: Option<Vec<u8>>,
}

fn config_path(state: &Path, home: &Path) -> Result<PathBuf, String> {
    match env::var("CITO_CONFIG_PATH") {
        Ok(raw) => expand_home_dir(&raw, "CITO_CONFIG_PATH", Some(&home.to_string_lossy())),
        Err(_) => Ok(state.join("config.json")),
    }
}

// Retain an existing profile's legacy label. A second profile must use a distinct
// label as well as a distinct filename, and must keep it if the first is removed.
fn profile_agent(state: &Path, home: &Path) -> Result<Agent, String> {
    use sha2::{Digest, Sha256};
    let base = launch_agent_plist_path(home);
    let state = crate::support::profile_target(state, |_| {})?;
    let config = crate::support::profile_target(&config_path(&state, home)?, |_| {})?;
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

fn publish(path: &Path, data: Option<&[u8]>) -> Result<(), String> {
    if let Some(bytes) = data {
        crate::support::atomic_write_target(path, bytes, Some(0o644), || Ok(()))
    } else {
        crate::core::update_work::if_present(fs::remove_file(path))
    }
}

/// Run under the profile config lock. A failed config publication restores the exact plist preimage.
pub fn with_launch_at_login<T>(
    enabled: bool,
    state: &Path,
    home: &Path,
    plugins: &LoadedPlugins,
    commit: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    change_agent(enabled, state, home, plugins, |_| commit())
}

fn change_agent<T>(
    enabled: bool,
    state: &Path,
    home: &Path,
    plugins: &LoadedPlugins,
    commit: impl FnOnce(PathBuf) -> Result<T, String>,
) -> Result<T, String> {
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
    let agent = profile_agent(state, home)?;
    let next = enabled
        .then(|| render(state, home, plugins, &agent.label))
        .transpose()?;
    publish(&agent.path, next.as_deref().map(str::as_bytes))?;
    commit(agent.path.clone()).map_err(|primary| {
        match publish(&agent.path, agent.previous.as_deref()) {
            Ok(()) => primary,
            Err(error) => format!("{primary}; LaunchAgent rollback failed: {error}"),
        }
    })
}

pub(super) fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn set_launch_at_login(
    enabled: bool,
    state_dir: &Path,
    home_dir: &Path,
    plugins: &LoadedPlugins,
) -> Result<PathBuf, String> {
    change_agent(enabled, state_dir, home_dir, plugins, Ok)
}

fn render(
    state_dir: &Path,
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
    let config_path = config_path(state_dir, home_dir)?;
    let config_env = if config_path != state_dir.join("config.json") {
        format!(
            "<key>CITO_CONFIG_PATH</key><string>{}</string>",
            escape_xml(&config_path.to_string_lossy())
        )
    } else {
        String::new()
    };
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
             {config_env}\n\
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
