pub mod config;
pub mod legacy;
pub mod props;
pub mod proto;
pub mod secret;
pub mod server;
pub mod text;
mod horizon;

// The launcher calls the crate-root `hooks()` that `#[mod_api::horizon_mod]` emits.
pub use horizon::hooks;

#[cfg(test)]
mod e2e_tests;
