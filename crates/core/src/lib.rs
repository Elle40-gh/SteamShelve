//! SteamShelve core: Steam discovery, `shortcuts.vdf` access, import planning,
//! SteamGridDB art, and save sync. Holds no UI code.

pub mod appimage;
pub mod apply;
pub mod art;
pub mod cloud;
pub mod config;
pub mod discovery;
pub mod launch;
pub mod manage;
pub mod names;
pub mod plan;
pub mod program;
pub mod saves;
pub mod scan;
pub mod setup;
pub mod shortcuts;
pub mod steam;
pub mod sync;
pub mod sync_log;
pub mod transfer;
pub mod vdf_binary;

/// Returns the SteamShelve version: `STEAMSHELVE_VERSION` at build time, else the Cargo
/// package version.
pub fn version() -> &'static str {
    option_env!("STEAMSHELVE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Returns the HTTP User-Agent, `steamshelve/<version>`.
pub(crate) fn user_agent() -> String {
    format!("steamshelve/{}", version())
}
