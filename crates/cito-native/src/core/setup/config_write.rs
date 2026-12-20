use super::action::SetupAction;
use serde_json::json;
use std::path::Path;

pub(crate) fn mutate_file<F>(
    target: &str,
    path: &Path,
    dry_run: bool,
    mode: Option<u32>,
    transform: F,
) -> Result<SetupAction, String>
where
    F: FnOnce(Option<&str>) -> Result<(String, Option<String>, String), String>,
{
    // Validate before acquiring the shared mutation lock or creating directories.
    crate::core::config::read_config_text(path)?;
    let mut detail = String::new();
    let mut conflict = false;
    let canonical = crate::support::publication_target(path)?;
    // Share the daemon's canonical .lock while retaining plugin mutation's
    // private backups and .cito.lock protocol inside this exclusion boundary.
    let action = crate::core::config::with_config_lock_mode(&canonical, dry_run, || {
        crate::support::mutate_with_mode(
            &json!({"op":"setup_apply","dry_run":dry_run}),
            target,
            &canonical,
            mode,
            |old| {
                let (status, next, description) = transform(old)?;
                detail = description;
                conflict = status == "conflict";
                Ok(if status == "unchanged" || conflict {
                    old.map(str::to_owned)
                } else {
                    next
                })
            },
        )
    })?;
    Ok(SetupAction {
        target: target.into(),
        path: action["path"].as_str().unwrap_or("").into(),
        status: if conflict {
            "conflict"
        } else {
            action["status"].as_str().unwrap_or("unchanged")
        }
        .into(),
        backup_path: action["backupPath"].as_str().map(str::to_owned),
        detail,
    })
}
