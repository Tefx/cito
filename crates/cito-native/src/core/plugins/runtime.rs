use super::discovery::selected_plugin_dir;
use super::manifest::{resolve_plugin_command, PluginDescriptor};
use super::profile::resolve_state_and_config_paths;
use serde_json::{json, Value};
use std::env;
use std::ffi::OsStr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Build a subprocess without involving a shell. Relative executable paths belong to the plugin.
pub fn plugin_command(plugin: &PluginDescriptor) -> Result<Command, String> {
    plugin_command_with_path(plugin, None).map_err(|error| execution_error(plugin, &error))
}

fn execution_error(plugin: &PluginDescriptor, error: &str) -> String {
    format!("PLUGIN_EXEC_FAILED: {}: {error}", plugin.id)
}

fn plugin_command_with_path(
    plugin: &PluginDescriptor,
    path: Option<&OsStr>,
) -> Result<Command, String> {
    let (executable, args) = plugin.command.split_first().ok_or("Empty plugin command")?;
    let mut command = Command::new(resolve_plugin_command(
        &plugin.plugin_dir,
        executable,
        path,
    )?);
    command.args(args).current_dir(&plugin.plugin_dir);
    // Session identity belongs to each request, never to the daemon's launcher.
    // Filter names, not their values: even a blank inherited hint must be removed.
    for key in plugin.launcher_env_keys.iter().chain(&plugin.caller_env) {
        command.env_remove(key);
    }
    for (key, _) in env::vars_os() {
        let name = key.to_string_lossy();
        if name.ends_with("_SESSION_ID")
            || name.ends_with("_SESSION_FILE")
            || name.ends_with("_SESSION_PATH")
            || name.ends_with("_THREAD_ID")
            || name.ends_with("_CONVERSATION_ID")
            || name == "CITO_ENDPOINT_PID"
        {
            command.env_remove(key);
        }
    }
    Ok(command)
}

pub fn plugin_request(plugin: &PluginDescriptor, request: &Value) -> Result<Value, String> {
    plugin_request_with_progress(plugin, request, Duration::from_secs(10), |_| Ok(()))
}

/// Run caller-owned progress checks while polling the child. An error aborts and reaps
/// the plugin process group, allowing the receiver to fail closed on lease loss.
pub fn plugin_request_with_progress(
    plugin: &PluginDescriptor,
    request: &Value,
    timeout: Duration,
    mut progress: impl FnMut(Duration) -> Result<(), String>,
) -> Result<Value, String> {
    plugin_request_with_child(plugin, request, timeout, |elapsed, _| progress(elapsed))
}

pub(in crate::core) fn plugin_request_with_child(
    plugin: &PluginDescriptor,
    request: &Value,
    timeout: Duration,
    mut progress: impl FnMut(Duration, u32) -> Result<(), String>,
) -> Result<Value, String> {
    let mut execute = || -> Result<Value, String> {
        let mut request = request.clone();
        if request.is_object() && request.get("plugin_dir").is_none_or(Value::is_null) {
            let plugin_dir = if plugin.is_builtin {
                let state_dir = match request["state_dir"].as_str() {
                    Some(path) => PathBuf::from(path),
                    None => resolve_state_and_config_paths()?.0,
                };
                selected_plugin_dir(&state_dir, plugin)
            } else {
                plugin.plugin_dir.clone()
            };
            request["plugin_dir"] = json!(plugin_dir);
        }
        if request["op"] == "resolve_caller" {
            request["env"] = crate::support::caller_env_from(
                plugin.caller_env.iter().map(String::as_str),
                |key| request["env"][key].as_str().map(str::to_owned),
            );
        }
        let path = request["env"]["PATH"].as_str().map(OsStr::new);
        let mut command = plugin_command_with_path(plugin, path)?;
        if let Some(env) = request["env"].as_object() {
            for (key, value) in env {
                if let Some(value) = value.as_str() {
                    command.env(key, value);
                }
            }
        }
        command
            .env("CITO_PLUGIN_GROUP_OWNER", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut input = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        input.push(b'\n');
        let output = crate::support::run_piped_command(
            command,
            Some(&input),
            timeout,
            [1_048_576, 65_536],
            Some(&mut progress),
        )?
        .ok_or("Plugin timed out")?;
        if !output.status.success() {
            return Err(format!(
                "Plugin exited {}: {}",
                output.status.code().unwrap_or(-1),
                crate::support::bounded_diagnostic(
                    &String::from_utf8_lossy(&output.stderr),
                    "Plugin process failed"
                )
            ));
        }
        let output = std::str::from_utf8(&output.stdout).map_err(|e| e.to_string())?;
        let mut lines = output.lines();
        let line = lines.next().ok_or("Plugin produced no response")?;
        if lines.any(|line| !line.trim().is_empty()) {
            return Err("Plugin produced more than one response line".into());
        }
        let response: Value =
            serde_json::from_str(line).map_err(|_| "Invalid plugin JSON".to_owned())?;
        if !response.is_object() {
            return Err("Plugin response must be a JSON object".into());
        }
        Ok(response)
    };
    execute().map_err(|error| execution_error(plugin, &error))
}

pub fn peek_plugin_exit(pid: u32) -> Result<Option<(bool, i32)>, String> {
    // SAFETY: siginfo is writable, pid belongs to an unreaped Child, and WNOWAIT
    // observes completion without releasing its PID or process-group ownership.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.to_string());
        }
    }
    if info.si_signo == 0 {
        return Ok(None);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let status = unsafe { info.si_status() };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let status = info.si_status;
    Ok(Some((
        info.si_code == libc::CLD_EXITED && status == 0,
        status,
    )))
}

/// A long-lived child must not inherit pipes or locks from concurrent workers.
/// Set CLOEXEC after fork so even descriptors opened during spawn are covered,
/// without closing Rust's exec-error pipe before exec.
pub(in crate::core) fn stdio_only_command(program: &Path) -> std::io::Result<Command> {
    let mut cmd = Command::new(program);
    // SAFETY: getdtablesize takes no arguments; only async-signal-safe fcntl runs after fork.
    let limit = unsafe { libc::getdtablesize() };
    if limit < 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe {
        cmd.pre_exec(move || {
            for fd in 3..limit {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
            }
            Ok(())
        });
    }
    Ok(cmd)
}
