//! The server mod's game-independent modules, compiled straight from `../src`: depending on the
//! server crate too would put two copies of the SDK (one per mod folder) in one lockfile.
#[path = "../../src/config.rs"]
pub mod config;
#[path = "../../src/legacy.rs"]
pub mod legacy;
#[path = "../../src/props.rs"]
pub mod props;
#[path = "../../src/proto.rs"]
pub mod proto;
#[path = "../../src/secret.rs"]
pub mod secret;
#[path = "../../src/server.rs"]
pub mod server;
#[path = "../../src/text.rs"]
pub mod text;
