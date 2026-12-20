//! Setup entry points; lifecycle implementation lives in focused submodules.
mod action;
mod app_bundle;
#[cfg(target_os = "macos")]
pub(crate) mod bundle_install;
mod cli;
mod config_write;
mod integration;
mod launch_agent;
mod publication;
#[cfg(target_os = "macos")]
mod relocation;
mod removal;
mod staging;
#[cfg(any(target_os = "linux", test))]
mod systemd;
#[cfg(test)]
mod tests;

pub use super::plugins::resolve_state_and_config_paths;
pub use action::SetupAction;
pub use app_bundle::build_mac_app_bundle_native;
pub use cli::run_setup_cli;
#[cfg(test)]
pub(crate) use config_write::mutate_file;
pub(super) use integration::IntegrationRemoval;
pub use integration::{
    apply_plugin_setup, inspect_setup_json, remove_plugin_setup, should_setup_harness,
    try_inspect_plugin_setup,
};
#[cfg(target_os = "macos")]
pub use launch_agent::with_launch_at_login;
pub(super) use launch_agent::{commit_login_item, inspect_profile as inspect_profile_login_item};
pub use launch_agent::{inspect_launch_at_login, launch_agent_plist_path, set_launch_at_login};
#[cfg(target_os = "macos")]
pub(crate) use publication::Candidate;
#[cfg(target_os = "macos")]
pub use relocation::handle_bundle_launch;
pub use removal::uninstall_setup_native;
pub(super) use removal::{
    acquire_daemon_owner, finish_data_purge, purge_database_files, reset_purge_config,
};
#[cfg(target_os = "macos")]
pub(super) use staging::contains_plugin_files;
pub use staging::{ensure_cli_shims_native, ensure_single_plugin_staged, is_staged_plugin_intact};
