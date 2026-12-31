//! Plugin manifests, discovery, execution, and local profile and daemon access.

mod daemon;
mod discovery;
mod manifest;
mod profile;
mod runtime;
#[cfg(test)]
mod tests;

pub use super::primitives::{
    canonical_hub_endpoint, hub_endpoint_url, parse_redirect_port, same_canonical_hub_endpoint,
    validate_harness_id, validate_hub_name, validate_nats_url, validate_oidc_url, CITO_VERSION,
};
pub use crate::support::now_ms;

#[cfg(test)]
pub use daemon::read_http_response;
pub use daemon::{
    daemon_version_satisfies, ensure_daemon, http_post_json, http_post_mcp, probe_daemon_health,
    publish_loopback_secret, read_loopback_secret, stop_daemon, verify_daemon_process,
    DaemonHealth, HttpResponse, LOOPBACK_AUTH_HEADER,
};
#[cfg(target_os = "macos")]
pub(super) use daemon::{
    ensure_daemon_reporting, native_app_bundle, verify_daemon_instance, RELOCATION_START,
};
pub(super) use daemon::{handover_stale_daemon, DaemonAdmission, APP_BUNDLE_ID};
pub(crate) use discovery::stable_path;
pub use discovery::{
    cleanup_retired_companion, load_plugins, load_plugins_readonly, plugin_roots_for_executable,
    resolve_bundled_plugin_dir, resolve_package_root, resolve_stable_package_root,
    selected_plugin_dir, staged_plugins_dir, LoadedPlugins,
};
pub(super) use discovery::{
    distribution_override, distribution_plugin, distribution_roots, load_plugins_from_roots,
    same_path,
};
#[cfg(test)]
pub(super) use manifest::parse_manifest;
pub(super) use manifest::read_manifest;
pub use manifest::{
    parse_manifest_dir, AutoListen, AutoListenMode, ChannelCapabilities, EntryPredicate,
    PluginDescriptor, ProcessMatcher, ServiceActionLabels,
};
pub use profile::{
    apply_hub_url_override, ensure_host_id, expand_home_dir, load_native_config,
    load_native_config_only, load_native_config_readonly, resolve_state_and_config_paths,
    system_home_dir, NativeConfig,
};
pub(super) use profile::{env_path, RELOCATION_LOCK};
pub(crate) use profile::{
    is_checked_cito_env_key, state_dir_from_env, validate_saved_profile,
    validate_saved_profile_for_mutation,
};
pub use runtime::{peek_plugin_exit, plugin_command, plugin_request, plugin_request_with_progress};
pub(super) use runtime::{plugin_request_with_child, stdio_only_command};
