pub mod agc;
pub mod audio;
pub mod config;
pub mod props;
pub mod mp3;
pub mod proto;
pub mod record;
pub mod screen;
pub mod secret;
pub mod voice;
mod horizon;

// The launcher calls the crate-root `hooks()` that `#[mod_api::horizon_mod]` emits.
pub use horizon::hooks;

#[cfg(test)]
mod tests {
    /// The mod packager takes only this folder's `src/`, so the protocol is a copy of the
    /// server's: `cp src/proto.rs src/secret.rs src/props.rs client/src/` after changing one.
    #[test]
    fn shared_files_match_the_server_copies() {
        assert_eq!(include_str!("proto.rs"), include_str!("../../src/proto.rs"), "proto.rs");
        assert_eq!(include_str!("secret.rs"), include_str!("../../src/secret.rs"), "secret.rs");
        assert_eq!(include_str!("props.rs"), include_str!("../../src/props.rs"), "props.rs");
    }
}

