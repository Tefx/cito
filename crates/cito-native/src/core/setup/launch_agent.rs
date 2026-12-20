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
    let plist = launch_agent_plist_path(home_dir);
    if let Ok(raw) = fs::read_to_string(plist) {
        raw.contains("com.tefx.cito.daemon") && raw.contains("<true/>")
    } else {
        false
    }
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
    let plist_path = launch_agent_plist_path(home_dir);
    if !enabled {
        match fs::remove_file(&plist_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        return Ok(plist_path);
    }
    ensure_cli_shims_native(state_dir, plugins)?;
    let bin_dir = state_dir.join("bin");
    let cito_bin = bin_dir.join("cito");
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let native = stable_path(&exe);
    // Resolve the registered outer application when the installation backing the shim has moved.
    let launch = r#"if [ -x "$1" ] && [ -x "$2" ]; then exec "$1" daemon; fi
app=$(/usr/bin/osascript -l JavaScript -e 'ObjC.import("AppKit"); const url = $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier("one.tefx.cito"); ObjC.unwrap(url.path);') || exit 1
[ -n "$app" ] && [ -x "$app/Contents/MacOS/Cito" ] || exit 1
exec "$app/Contents/MacOS/Cito" daemon"#;
    let path_val = format!(
        "{}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        bin_dir.display()
    );
    let config_path = match env::var("CITO_CONFIG_PATH") {
        Ok(raw) => expand_home_dir(&raw, "CITO_CONFIG_PATH", Some(&home_dir.to_string_lossy()))?,
        Err(_) => state_dir.join("config.json"),
    };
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
           <string>com.tefx.cito.daemon</string>\n\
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
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    crate::support::atomic_write_with_mode(&plist_path, xml.as_bytes(), Some(0o644))?;
    Ok(plist_path)
}
