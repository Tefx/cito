//! Application bundle assembly with symlink-preserving resource copying.
#[cfg(not(target_os = "macos"))]
use super::publication::publish_directory_generation;
use super::publication::{copy_dir_recursive, Candidate};
use super::staging::{ensure_cli_shims_native, plugin_source_only};
use crate::core::primitives::CITO_VERSION;
use crate::plugins::{
    distribution_roots, expand_home_dir, load_plugins_from_roots, resolve_package_root,
    LoadedPlugins,
};
#[cfg(not(target_os = "macos"))]
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

// Finalize the private candidate, including resources created by codesign.
// Never follow a copied symlink when changing permissions.
fn finalize_bundle(path: &Path) -> std::io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(meta.len());
    }
    let executable = meta.is_dir() || meta.permissions().mode() & 0o100 != 0;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
    )?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    fs::read_dir(path)?.try_fold(0, |bytes, entry| {
        Ok(bytes + finalize_bundle(&entry?.path())?)
    })
}

pub fn build_mac_app_bundle_native(
    dest_dir: Option<&str>,
    state_dir: &Path,
    plugins: &LoadedPlugins,
) -> Result<(PathBuf, u64), String> {
    let (app, bytes, _previous) =
        build_mac_app_bundle_from_root(dest_dir, state_dir, plugins, &resolve_package_root())?;
    Ok((app, bytes))
}

pub(super) struct BundleInputs {
    pub(super) destination: PathBuf,
    #[cfg(target_os = "macos")]
    selected: Option<super::bundle_install::Generation>,
    ui: PathBuf,
    icon: PathBuf,
    shipped: Vec<crate::plugins::PluginDescriptor>,
}

/// Resolve the same distribution and destination for preview and publication.
pub(super) fn bundle_inputs(
    dest_dir: Option<&str>,
    state_dir: &Path,
    pkg_root: &Path,
) -> Result<BundleInputs, String> {
    let destination = resolve_app_bundle_path(dest_dir, state_dir)?;
    for path in destination
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
    {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() || meta.is_symlink() && path.is_dir() => break,
            Ok(_) => return Err(format!("Not a directory: {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    #[cfg(target_os = "macos")]
    let selected = super::bundle_install::managed_target(&destination)?;
    let ui_relative = "Cito.app/Contents/MacOS/cito-ui";
    let ui = [
        pkg_root.join("bin/cito-ui-darwin-arm64"),
        pkg_root.join("Helpers").join(ui_relative),
        pkg_root.join("Helpers/cito-ui"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .ok_or("App bundle requires cito-ui")?;
    let ui_file = fs::File::open(&ui).map_err(|e| e.to_string())?;
    if ui_file
        .metadata()
        .map_err(|e| e.to_string())?
        .permissions()
        .mode()
        & 0o100
        == 0
    {
        return Err("App bundle requires cito-ui to be executable by its owner".into());
    }
    let icon = [
        pkg_root.join("bin/AppIcon.icns"),
        pkg_root.join("Resources/AppIcon.icns"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .ok_or("App bundle requires AppIcon.icns")?;
    fs::File::open(&icon).map_err(|e| format!("Cannot read {}: {e}", icon.display()))?;
    // Package the distribution for each ID, never user overrides or staging.
    let roots: Vec<_> = distribution_roots(pkg_root, Some(state_dir))
        .map(|dir| (dir, true))
        .collect();
    let shipped = load_plugins_from_roots(&roots, None, false, |_| true).plugins;
    for plugin in &shipped {
        if !plugin.command_is_executable_in(&plugin.plugin_dir) {
            return Err(format!(
                "PLUGIN_LOAD_ERROR: Invalid bundle executable for {}",
                plugin.id
            ));
        }
    }
    Ok(BundleInputs {
        destination,
        #[cfg(target_os = "macos")]
        selected,
        ui,
        icon,
        shipped,
    })
}

pub(super) fn build_mac_app_bundle_from_root(
    dest_dir: Option<&str>,
    state_dir: &Path,
    plugins: &LoadedPlugins,
    pkg_root: &Path,
) -> Result<(PathBuf, u64, Candidate), String> {
    let BundleInputs {
        destination,
        #[cfg(target_os = "macos")]
        selected,
        ui,
        icon,
        shipped,
    } = bundle_inputs(dest_dir, state_dir, pkg_root)?;
    // Keep the bundle name intact across exchange: proc_pidpath follows the
    // displaced daemon into staging and loses its executable on unlink.
    let parent = destination.parent().ok_or("Missing application parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let _lock = super::bundle_install::lock_destination(parent)?;
    #[cfg(target_os = "macos")]
    let previous = super::bundle_install::private_stage(parent)?;
    #[cfg(not(target_os = "macos"))]
    let previous = {
        let stage = parent.join(format!(".Cito-{}", crate::support::try_random_hex(12)?));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&stage)
            .map_err(|e| e.to_string())?;
        Candidate(stage)
    };
    let app_path = previous.0.join(destination.file_name().unwrap());
    let contents_dir = app_path.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let helpers_dir = contents_dir.join("Helpers");
    let resources_dir = contents_dir.join("Resources");

    fs::create_dir_all(&macos_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&helpers_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&resources_dir).map_err(|e| e.to_string())?;

    let info_plist = |identifier: &str, executable: &str| {
        format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>CFBundleIdentifier</key>\n\
           <string>{identifier}</string>\n\
           <key>CFBundleName</key>\n\
           <string>Cito</string>\n\
           <key>CFBundleDisplayName</key>\n\
           <string>Cito</string>\n\
           <key>CFBundleExecutable</key>\n\
           <string>{executable}</string>\n\
           <key>CFBundleIconFile</key>\n\
           <string>AppIcon</string>\n\
           <key>CFBundleIconName</key>\n\
           <string>AppIcon</string>\n\
           <key>CFBundleShortVersionString</key>\n\
           <string>{CITO_VERSION}</string>\n\
           <key>CFBundleVersion</key>\n\
           <string>{CITO_VERSION}</string>\n\
           <key>CFBundlePackageType</key>\n\
           <string>APPL</string>\n\
           <key>LSUIElement</key>\n\
           <true/>\n\
           <key>LSMinimumSystemVersion</key>\n\
           <string>13.0</string>\n\
         </dict>\n\
         </plist>\n"
    )
    };
    fs::write(
        contents_dir.join("Info.plist"),
        info_plist(crate::plugins::APP_BUNDLE_ID, "Cito"),
    )
    .map_err(|e| e.to_string())?;

    let launcher = r#"#!/bin/sh
set -e
INVOKED_AS="$(basename "$0")"
SOURCE="$0"
while [ -L "$SOURCE" ]; do
  DIR="$(cd -P "$(dirname "$SOURCE")" && pwd)"
  TARGET="$(readlink "$SOURCE")"
  case "$TARGET" in
    /*) SOURCE="$TARGET" ;;
    *) SOURCE="$DIR/$TARGET" ;;
  esac
done
APP_CONTENTS="$(cd -P "$(dirname "$SOURCE")/.." && pwd)"
export CITO_BUILTIN_PLUGINS_DIR="${CITO_BUILTIN_PLUGINS_DIR:-$APP_CONTENTS/Resources/plugins}"
export CITO_UI_BINARY="${CITO_UI_BINARY:-$APP_CONTENTS/Helpers/Cito.app/Contents/MacOS/cito-ui}"
if [ "$INVOKED_AS" = "cito-mcp" ]; then
  export CITO_ENDPOINT_PID="${CITO_ENDPOINT_PID:-$PPID}"
  if [ "$#" -eq 0 ]; then
    exec "$APP_CONTENTS/Helpers/cito-native" mcp-stdio
  fi
  exec "$APP_CONTENTS/Helpers/cito-native" "$@"
fi
case "$INVOKED_AS:${1:-}" in
  Cito:|Cito:-psn_*)
    exec "$APP_CONTENTS/Helpers/cito-native" setup --open-app
    ;;
esac
exec "$APP_CONTENTS/Helpers/cito-native" "$@"
"#;
    let launcher_path = macos_dir.join("Cito");
    fs::write(&launcher_path, launcher).map_err(|e| e.to_string())?;
    fs::set_permissions(&launcher_path, fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;

    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let helper_native = helpers_dir.join("cito-native");
    fs::copy(&exe, &helper_native).map_err(|e| e.to_string())?;
    fs::set_permissions(&helper_native, fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;

    let ui_relative = "Cito.app/Contents/MacOS/cito-ui";
    let ui_contents = helpers_dir.join("Cito.app/Contents");
    let helper_ui = helpers_dir.join(ui_relative);
    fs::create_dir_all(ui_contents.join("MacOS")).map_err(|e| e.to_string())?;
    fs::create_dir_all(ui_contents.join("Resources")).map_err(|e| e.to_string())?;
    fs::copy(&ui, &helper_ui).map_err(|e| e.to_string())?;
    if fs::metadata(&helper_ui)
        .map_err(|e| e.to_string())?
        .permissions()
        .mode()
        & 0o100
        == 0
    {
        return Err("App bundle requires cito-ui to be executable by its owner".into());
    }
    fs::write(
        ui_contents.join("Info.plist"),
        info_plist("one.tefx.cito.ui", "cito-ui"),
    )
    .map_err(|e| e.to_string())?;
    // Preserve the daemon and release tooling's existing helper path without a second binary.
    symlink(ui_relative, helpers_dir.join("cito-ui")).map_err(|e| e.to_string())?;

    fs::copy(&icon, resources_dir.join("AppIcon.icns")).map_err(|e| e.to_string())?;

    for plugin in shipped {
        let destination = resources_dir.join("plugins").join(&plugin.id);
        copy_dir_recursive(&plugin.plugin_dir, &destination, plugin_source_only)?;
        if !plugin.command_is_executable_in(&destination) {
            return Err(format!(
                "PLUGIN_LOAD_ERROR: Invalid bundle executable for {}",
                plugin.id
            ));
        }
    }

    fs::copy(
        resources_dir.join("AppIcon.icns"),
        ui_contents.join("Resources/AppIcon.icns"),
    )
    .map_err(|e| e.to_string())?;

    let _ = Command::new("/usr/bin/xattr")
        .args(["-cr", &app_path.to_string_lossy()])
        .status();

    let sign_id = ["CITO_CODESIGN_IDENTITY", "APPLE_SIGNING_IDENTITY"]
        .into_iter()
        .find_map(|key| env::var(key).ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_default();
    let status = if !sign_id.trim().is_empty() {
        Command::new("/usr/bin/codesign")
            .args([
                "--force",
                "--options",
                "runtime",
                "--timestamp",
                "--deep",
                "--sign",
                sign_id.trim(),
                &app_path.to_string_lossy(),
            ])
            .status()
    } else {
        Command::new("/usr/bin/codesign")
            .args(["-s", "-", "--force", "--deep", &app_path.to_string_lossy()])
            .status()
    }
    .map_err(|e| format!("Cannot run codesign for {}: {e}", app_path.display()))?;
    if !status.success() {
        return Err(format!(
            "codesign failed for {}: {status}",
            app_path.display()
        ));
    }

    let bytes = finalize_bundle(&app_path).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let previous = {
        if super::bundle_install::managed_target(&destination)? != selected {
            return Err("Destination changed during application build".into());
        }
        let published = super::bundle_install::publish_app(previous, &destination, selected)?;
        if let Err(error) = ensure_cli_shims_native(state_dir, plugins) {
            return Err(published.rollback_error(format!("CLI shim update failed: {error}")));
        }
        published.commit()
    };
    #[cfg(not(target_os = "macos"))]
    {
        publish_directory_generation(&app_path, &destination, false)?;
        ensure_cli_shims_native(state_dir, plugins)
            .map_err(|e| format!("Application published; CLI shim update incomplete: {e}"))?;
    }
    Ok((destination, bytes, previous))
}

pub(super) fn resolve_app_bundle_path(
    dest_dir: Option<&str>,
    state_dir: &Path,
) -> Result<PathBuf, String> {
    let base_dest = match dest_dir {
        Some(dest) => expand_home_dir(dest, "destDir", None)?,
        None => state_dir.join("Applications"),
    };
    Ok(if base_dest.extension().is_some_and(|ext| ext == "app") {
        base_dest.components().collect()
    } else {
        base_dest.join("Cito.app")
    })
}
