use super::{
    atomic_write, home, now_ms, read_json, remember_process, run_command_with_timeout, state,
    Result,
};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub fn normalize_repo(origin: &str) -> Option<String> {
    let remote = origin.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = if let Some((_, rest)) = remote.split_once("://") {
        rest.split_once('/')?.1
    } else if remote.split_once('@').is_some() {
        remote.split_once(':')?.1
    } else {
        return None;
    };
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

fn git_value(cwd: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut command = Command::new("git");
    command
        .args(["-C", cwd])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(key);
    }
    let output = run_command_with_timeout(command, Duration::from_secs(1)).ok()??;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}
fn git_metadata(req: &Value, cwd: &str) -> (Option<String>, Option<String>) {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let Some((root, marker)) = Path::new(cwd).ancestors().find_map(|path| {
        let marker = path.join(".git");
        marker.exists().then_some((path, marker))
    }) else {
        return (None, None);
    };
    let git = if marker.is_dir() {
        marker.clone()
    } else {
        let Ok(content) = std::fs::read_to_string(&marker) else {
            return (None, None);
        };
        let Some(path) = content.trim().strip_prefix("gitdir: ") else {
            return (None, None);
        };
        root.join(path)
    };
    let common = std::fs::read_to_string(git.join("commondir"))
        .ok()
        .map(|path| git.join(path.trim()))
        .unwrap_or_else(|| git.clone());
    let metadata = || {
        json!([
            marker.clone(),
            git.join("HEAD"),
            git.join("config.worktree"),
            common.join("config"),
            home(req).join(".gitconfig"),
            home(req).join(".config/git/config")
        ]
        .iter()
        .map(|path| path.metadata().ok().map(|m| json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        ])))
        .collect::<Vec<_>>())
    };
    let before = metadata();
    let path = state(req)
        .join("git-cache")
        .join(format!("{:x}.json", Sha256::digest(cwd.as_bytes())));
    let cached = read_json(&path).unwrap_or(Value::Null);
    // A slow reconciliation also observes indirect Git configuration includes.
    if cached["metadata"] == before
        && cached["at_ms"]
            .as_u64()
            .is_some_and(|at| now_ms().saturating_sub(at) < 300_000)
    {
        return (
            cached["repo"].as_str().map(str::to_owned),
            cached["branch"].as_str().map(str::to_owned),
        );
    }
    let repo =
        git_value(cwd, &["remote", "get-url", "origin"]).and_then(|url| normalize_repo(&url));
    let branch = git_value(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .or_else(|| git_value(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]));
    if before == metadata() && branch.is_some() {
        let _ = atomic_write(
            &path,
            json!({"metadata":before,"at_ms":now_ms(),"repo":repo,"branch":branch})
                .to_string()
                .as_bytes(),
        );
    }
    (repo, branch)
}

/// Cache a file projection by vnode identity, length, and nanosecond modification time.
/// Save only stable observations; a concurrent writer invalidates the next read.
pub fn cached_file_projection(
    req: &Value,
    namespace: &str,
    source: &Path,
    read: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let key = || -> Result<Value> {
        let m = source.metadata().map_err(|e| e.to_string())?;
        Ok(json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        ]))
    };
    let before = key()?;
    let path = state(req).join(namespace).join(format!(
        "{:x}.json",
        Sha256::digest(source.as_os_str().as_encoded_bytes())
    ));
    let cached = read_json(&path).unwrap_or(Value::Null);
    if cached["metadata"] == before {
        if let Some(value) = cached.get("value") {
            return Ok(value.clone());
        }
    }
    let value = read()?;
    if key().is_ok_and(|after| after == before) {
        // Cache publication is optional; source failures above are not.
        let _ = atomic_write(
            &path,
            json!({"metadata":before,"value":value})
                .to_string()
                .as_bytes(),
        );
    }
    Ok(value)
}
/// Title for an agent session without a user override. Older providers that
/// emitted a cwd-derived title without provenance remain compatible.
pub fn session_title<'a>(row: &'a Value, about: &'a str) -> &'a str {
    let text = |key: &str| row[key].as_str().unwrap_or_default().trim();
    let cwd = Path::new(text("cwd"))
        .file_name()
        .and_then(|part| part.to_str())
        .filter(|part| *part != "~")
        .unwrap_or_default();
    let name = text("title");
    let explicit = row["title_is_fallback"].as_bool().map_or(
        name != cwd && !(cwd.is_empty() && name == "session"),
        |fallback| !fallback,
    );
    let repo = text("repo")
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    [if explicit { name } else { "" }, repo, cwd, about.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

pub fn caller(
    req: &Value,
    id: &str,
    sid: &str,
    cwd: &str,
    pid: Option<u32>,
    title: Option<&str>,
) -> Value {
    let fallback_cwd = if cwd.trim().is_empty() {
        std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    };
    let cwd = fallback_cwd.as_deref().unwrap_or(cwd);
    let (repo, branch) = git_metadata(req, cwd);
    let title = title.filter(|title| !title.trim().is_empty());
    let mut row = json!({"harness":id,"session_id":sid,"cwd":cwd,"repo":repo,"branch":branch,
        "title":title,"title_is_fallback":title.is_none(),"endpoint_pid":pid});
    row["title"] = json!(session_title(&row, ""));
    remember_process(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_configuration_invalidates_cached_origin() {
        let dir = std::env::temp_dir().join(super::super::random_uuid_v4());
        std::fs::create_dir(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .env_clear()
                .env("HOME", &dir)
                .current_dir(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "extensions.worktreeConfig", "true"]);
        let req = json!({"state_dir":dir,"env":{"HOME":dir}});
        for repo in ["acme/first", "acme/other"] {
            git(&[
                "config",
                "--worktree",
                "remote.origin.url",
                &format!("https://example.com/{repo}.git"),
            ]);
            assert_eq!(
                git_metadata(&req, dir.to_str().unwrap()).0.as_deref(),
                Some(repo)
            );
            assert_eq!(std::fs::read_dir(dir.join("git-cache")).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_projection_cache_tracks_metadata_and_skips_unchanged_parse_and_write() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "cito-file-cache-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let result = (|| {
            let source = dir.join("session.jsonl");
            std::fs::write(&source, "first").map_err(|e| e.to_string())?;
            let req = json!({"state_dir":dir});
            let reads = std::cell::Cell::new(0);
            let read = || {
                reads.set(reads.get() + 1);
                Ok(json!(
                    std::fs::read_to_string(&source).map_err(|e| e.to_string())?
                ))
            };
            assert_eq!(
                cached_file_projection(&req, "cache", &source, read)?,
                "first"
            );
            assert_eq!(
                cached_file_projection(&req, "cache", &source, read)?,
                "first"
            );
            assert_eq!(reads.get(), 1);
            let replacement = dir.join("replacement");
            std::fs::write(&replacement, "other").map_err(|e| e.to_string())?;
            std::fs::rename(&replacement, &source).map_err(|e| e.to_string())?;
            assert_eq!(
                cached_file_projection(&req, "cache", &source, read)?,
                "other"
            );
            assert_eq!(
                reads.get(),
                2,
                "Same-size replacement invalidates by vnode identity"
            );
            // A non-directory is an unwritable cache even under privileged test runners.
            std::fs::write(dir.join("blocked"), "").unwrap();
            assert_eq!(
                cached_file_projection(&req, "blocked", &source, read)?,
                "other"
            );
            assert!(cached_file_projection(&req, "blocked", &source, || Err(
                "source failure".into()
            ))
            .is_err());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(dir);
        result
    }
}
