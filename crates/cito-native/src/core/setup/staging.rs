use super::publication::{copy_dir_recursive, publish_directory, Candidate};
use crate::core::primitives::CITO_VERSION;
use crate::plugins::{
    self, resolve_package_root, selected_plugin_dir, stable_path, staged_plugins_dir,
    LoadedPlugins, PluginDescriptor,
};
use crate::support::{shell_quote, try_random_hex};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub fn is_staged_plugin_intact(state_dir: &Path, plugin: &PluginDescriptor) -> bool {
    let source = plugin
        .is_builtin
        .then(|| plugins::distribution_plugin(&resolve_package_root(), Some(state_dir), &plugin.id))
        .flatten();
    is_plugin_dir_intact(
        &selected_plugin_dir(state_dir, plugin),
        plugin,
        source.as_ref(),
        false,
    )
}

fn is_plugin_dir_intact(
    dir: &Path,
    plugin: &PluginDescriptor,
    source: Option<&PluginDescriptor>,
    compare_contents: bool,
) -> bool {
    if !dir.join("plugin.json").is_file() {
        return false;
    }
    if !plugin.command_is_executable_in(dir) {
        return false;
    }
    !plugin.is_builtin
        || (plugins::read_manifest(dir)
            .ok()
            .is_some_and(|manifest| manifest["version"].as_str() == Some(CITO_VERSION))
            && source.is_some_and(|p| contains_plugin_files(&p.plugin_dir, dir, compare_contents)))
}

pub(in crate::core) fn contains_plugin_files(
    source: &Path,
    target: &Path,
    compare_contents: bool,
) -> bool {
    fn equal_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
        use std::io::Read;
        let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
        let (mut left, mut right) = ([0; 16 * 1024], [0; 16 * 1024]);
        loop {
            let n = a.read(&mut left)?;
            if n == 0 {
                return Ok(b.read(&mut right)? == 0);
            }
            b.read_exact(&mut right[..n])?;
            if left[..n] != right[..n] {
                return Ok(false);
            }
        }
    }
    if plugins::same_path(source, target) {
        return true;
    }
    let (Ok(entries), Ok(staged_entries)) = (fs::read_dir(source), fs::read_dir(target)) else {
        return false;
    };
    let mut count = 0;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        if plugin_source_only(&entry.file_name(), kind) {
            continue;
        }
        count += 1;
        let staged = target.join(entry.file_name());
        let Ok(meta) = fs::symlink_metadata(&staged) else {
            return false;
        };
        let path = entry.path();
        if kind != meta.file_type() {
            return false;
        }
        let equal = if kind.is_dir() {
            contains_plugin_files(&path, &staged, compare_contents)
        } else if kind.is_symlink() {
            fs::read_link(path)
                .is_ok_and(|link| fs::read_link(staged).is_ok_and(|other| link == other))
        } else {
            kind.is_file()
                && entry.metadata().is_ok_and(|source| {
                    source.len() == meta.len()
                        && (source.permissions().mode() & 0o100 == 0
                            || meta.permissions().mode() & 0o100 != 0)
                })
                && (!compare_contents || equal_bytes(&path, &staged).unwrap_or(false))
        };
        if !equal {
            return false;
        }
    }
    staged_entries.count() == count
}

pub fn ensure_cli_shims_native(
    state_dir: &Path,
    plugins: &LoadedPlugins,
) -> Result<Vec<PathBuf>, String> {
    ensure_plugins_staged(state_dir, plugins.plugins.iter().filter(|p| p.is_builtin))
}

/// Repair one app without changing any other app's staged installation.
pub fn ensure_single_plugin_staged(
    state_dir: &Path,
    plugin: &PluginDescriptor,
) -> Result<Vec<PathBuf>, String> {
    ensure_plugins_staged(state_dir, std::iter::once(plugin).filter(|p| p.is_builtin))
}

pub(super) fn check_staging_paths(state_dir: &Path) -> Result<(), String> {
    for path in [
        state_dir.join("runtime"),
        state_dir.join("bin"),
        staged_plugins_dir(state_dir),
    ] {
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                return Err(format!("Not a directory: {}", path.display()))
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.to_string()),
        }
    }
    if plugins::same_path(&staged_plugins_dir(state_dir), &state_dir.join("plugins")) {
        return Err("Runtime staging cannot share the user plugin directory".into());
    }
    Ok(())
}

fn ensure_plugins_staged<'a>(
    state_dir: &Path,
    plugins: impl Iterator<Item = &'a PluginDescriptor>,
) -> Result<Vec<PathBuf>, String> {
    check_staging_paths(state_dir)?;
    let runtime = state_dir.join("runtime");
    fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
    let _lock = crate::support::FileLock::acquire(&runtime.join("staging.lock"))?;
    check_staging_paths(state_dir)?;
    plugins::cleanup_retired_companion(state_dir)?;
    let candidate = runtime.join(format!(".staging-{}", try_random_hex(12)?));
    fs::create_dir(&candidate).map_err(|e| e.to_string())?;
    let _cleanup = Candidate(candidate.clone());
    let plugins_dir = staged_plugins_dir(state_dir);
    let mut written = Vec::new();
    let mut publications = Vec::new();
    let package = resolve_package_root();
    for plugin in plugins {
        let target = plugins_dir.join(&plugin.id);
        let bundled = plugins::distribution_plugin(&package, Some(state_dir), &plugin.id);
        // Explicit setup and repair compare contents; recurring checks use metadata.
        if is_plugin_dir_intact(&target, plugin, bundled.as_ref(), true) {
            continue;
        }
        let source = bundled
            .as_ref()
            .filter(|p| p.command_is_executable_in(&p.plugin_dir))
            .unwrap_or(plugin);
        if !source.command_is_executable_in(&source.plugin_dir) {
            return Err(format!(
                "PLUGIN_LOAD_ERROR: Invalid staged executable for {}",
                plugin.id
            ));
        }
        if plugins::same_path(&source.plugin_dir, &target) {
            continue;
        }
        let staged = candidate.join("plugins").join(&plugin.id);
        copy_dir_recursive(&source.plugin_dir, &staged, plugin_source_only)?;
        let parsed = plugins::parse_manifest_dir(&staged, true)?;
        if !parsed.command_is_executable_in(&staged) {
            return Err(format!(
                "PLUGIN_LOAD_ERROR: Invalid staged executable for {}",
                plugin.id
            ));
        }
        publications.push((staged, target.clone()));
        written.push(target);
    }
    let bin = state_dir.join("bin");
    let shims = cli_shims(state_dir)?;
    let staged_bin = stage_shims(&bin, &candidate, &shims)?;
    // Validate every candidate and shim before changing any published generation.
    for (staged, target) in publications {
        publish_directory(&staged, &target)?;
    }
    if let Some(staged) = staged_bin {
        publish_directory(&staged, &bin)?;
        written.extend(shims.iter().map(|(name, _)| bin.join(name)));
    }
    Ok(written)
}

pub(super) fn cli_shims(state_dir: &Path) -> Result<[(&'static str, String); 2], String> {
    let exe = stable_path(&env::current_exe().map_err(|e| e.to_string())?);
    let exe = shell_quote(&exe.to_string_lossy());
    // A detached distribution (e.g. a container) may not live beside the binary.
    // Carry its source forward; discovery already knows where the runtime generation lives.
    let distribution = plugins::distribution_override(Some(state_dir))
        .map(|dir| {
            format!(
                "export CITO_BUILTIN_PLUGINS_DIR={}\n",
                shell_quote(&dir.to_string_lossy())
            )
        })
        .unwrap_or_default();
    Ok(["cito", "cito-mcp"].map(|name| {
        let entry = if name == "cito-mcp" {
            format!("export CITO_ENDPOINT_PID=\"${{CITO_ENDPOINT_PID:-$PPID}}\"\nif [ \"$#\" -eq 0 ]; then\n  exec {exe} mcp-stdio\nfi\n")
        } else {
            String::new()
        };
        let script = format!("#!/bin/sh\n{distribution}{entry}exec {exe} \"$@\"\n");
        (name, script)
    }))
}

pub(super) fn matches_cli_shim(path: &Path, meta: &fs::Metadata, script: &str) -> bool {
    meta.is_file()
        && meta.permissions().mode() & 0o7777 == 0o755
        && meta.len() == script.len() as u64
        && fs::read(path).is_ok_and(|bytes| bytes == script.as_bytes())
}

fn stage_shims(
    bin: &Path,
    candidate: &Path,
    shims: &[(&str, String)],
) -> Result<Option<PathBuf>, String> {
    let bin_dir = candidate.join("bin");
    match fs::symlink_metadata(bin) {
        Ok(meta) if meta.is_dir() => {
            if meta.permissions().mode() & 0o7777 == 0o700
                && shims.iter().all(|(name, script)| {
                    let path = bin.join(name);
                    fs::symlink_metadata(&path)
                        .is_ok_and(|meta| matches_cli_shim(&path, &meta, script))
                })
            {
                return Ok(None);
            }
            copy_dir_recursive(bin, &bin_dir, |_, _| false)?;
        }
        Ok(_) => return Err(format!("Not a directory: {}", bin.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    for (name, script) in shims {
        let shim_path = bin_dir.join(name);
        // Generated shims replace copied entries; resource symlinks stay untouched.
        match fs::symlink_metadata(&shim_path) {
            Ok(_) => fs::remove_file(&shim_path).map_err(|e| e.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        fs::write(&shim_path, script).map_err(|e| e.to_string())?;
        fs::set_permissions(&shim_path, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    Ok(Some(bin_dir))
}

pub(super) fn plugin_source_only(name: &std::ffi::OsStr, kind: fs::FileType) -> bool {
    !kind.is_dir() && (name == "README.md" || name.as_encoded_bytes().ends_with(b".rs"))
}
