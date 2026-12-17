//! `config/voicechat/voicechat-server.properties` and `translations.properties`, same keys,
//! defaults, ranges and comments as SVC's ConfigBuilder files.

use crate::proto::{Codec, MAX_MTU_SIZE, MAX_OPUS_PAYLOAD_SIZE, MIN_MTU_SIZE, MOD_VERSION};
use crate::props::{boolean, dbl, int, load, Entry};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub port: i32,
    pub bind_address: String,
    pub max_voice_distance: f64,
    pub whisper_distance: f64,
    pub codec: Codec,
    pub mtu_size: i32,
    pub tcp_rate_limit: i32,
    pub packet_queue_size: i32,
    pub keep_alive: i32,
    pub enable_groups: bool,
    pub voice_host: String,
    pub allow_recording: bool,
    pub spectator_interaction: bool,
    pub spectator_player_possession: bool,
    pub force_voice_chat: bool,
    pub login_timeout: i32,
    pub broadcast_range: f64,
    pub allow_pings: bool,
    pub use_natives: bool,
    pub threaded_server_support: bool,
    pub backwards_compatibility: bool,
}

#[derive(Clone, Debug)]
pub struct Translations {
    pub force_voicechat_kick_message: String,
    pub voicechat_not_compatible_message: String,
    pub voicechat_needed_for_command_message: String,
    pub player_command_message: String,
}

macro_rules! e {
    ($k:literal, $d:expr, $($c:literal),+) => { Entry { key: $k, default: $d.to_string(), comments: &[$($c),+] } };
}

impl ServerConfig {
    pub fn load(path: &Path) -> Self {
        // Our own wording: only the keys, defaults and ranges have to match the original mod.
        let entries = [
            e!("port", 24454, "UDP port that voice audio travels on, separate from the game's own connection.",
                "-1 reuses the game server's port. Avoid that: the game's server query listens for UDP",
                "on that port too, and sharing it can bring the server down.",
                "Dedicated servers only."),
            e!("bind_address", "", "Local address the voice socket listens on.",
                "Empty: take 'server-ip' from server.properties. '*': listen on every address.",
                "Dedicated servers only."),
            e!("max_voice_distance", "48.0", "How far, in blocks, normal speech carries"),
            e!("whisper_distance", "24.0", "How far, in blocks, a whisper carries"),
            e!("codec", "VOIP", "Opus mode the clients encode with: VOIP, AUDIO or RESTRICTED_LOWDELAY"),
            e!("mtu_size", MAX_OPUS_PAYLOAD_SIZE, "Largest audio packet allowed, in bytes",
                "Small values can break audio"),
            e!("tcp_rate_limit", 16, "Voice chat control messages a player may send each second over the game connection",
                "(group changes, muting, turning voice chat on or off). -1 means no limit; otherwise it must be above 0"),
            e!("packet_queue_size", 16384, "How many incoming voice packets may wait to be handled before more are dropped"),
            e!("keep_alive", 1000, "Milliseconds between keep-alive packets",
                "Higher values make clients time out"),
            e!("enable_groups", true, "Whether players may create and join groups"),
            e!("voice_host", "", "Address clients should connect to for voice, if it differs from the game's",
                "A host, host:port ('example.com:24454') or just a port ('24454'). Leave empty unless you need it",
                "Dedicated servers only."),
            e!("allow_recording", true, "Whether clients may record what they hear"),
            e!("spectator_interaction", false, "Whether players in spectator mode can be heard by others"),
            e!("spectator_player_possession", false, "Whether a spectator watching through a player's eyes talks as that player"),
            e!("force_voice_chat", false, "Kick players who join without the voice chat mod"),
            e!("login_timeout", 10000, "Milliseconds to wait for a joining player's client to answer before kicking them",
                "Only used when force_voice_chat is true"),
            e!("broadcast_range", "-1.0", "How far from a speaker, in blocks, players receive their audio",
                "Below 0: max_voice_distance"),
            e!("allow_pings", true, "Answer ping packets from outside tools that check the voice port"),
            e!("use_natives", true, "Kept for compatibility with the original config; this port loads no native libraries"),
            e!("threaded_server_support", false, "Kept for compatibility with the original config; Horizon runs the voice server on its own threads either way"),
            e!("backwards_compatibility", false, "Let 2.5.x and 2.6.x clients connect (experimental)",
                "Less secure: old clients send their player id instead of a connection id and skip the address check"),
        ];
        let v = load(path, &[format!("Voice chat server settings (Simple Voice Chat {MOD_VERSION} compatible)")], &entries);
        let tcp = int(&v, "tcp_rate_limit", 16, -1, 1024);
        Self {
            port: int(&v, "port", 24454, -1, 65535),
            bind_address: v["bind_address"].clone(),
            max_voice_distance: dbl(&v, "max_voice_distance", 48.0, 1.0, 1_000_000.0),
            whisper_distance: dbl(&v, "whisper_distance", 24.0, 1.0, 1_000_000.0),
            codec: Codec::parse(&v["codec"]).unwrap_or(Codec::Voip),
            mtu_size: int(&v, "mtu_size", MAX_OPUS_PAYLOAD_SIZE as i32, MIN_MTU_SIZE, MAX_MTU_SIZE),
            // "must be greater than 0 in all other cases": 0 falls back to the default.
            tcp_rate_limit: if tcp == 0 { 16 } else { tcp },
            packet_queue_size: int(&v, "packet_queue_size", 16384, 64, i32::MAX),
            keep_alive: int(&v, "keep_alive", 1000, 1000, i32::MAX),
            enable_groups: boolean(&v, "enable_groups", true),
            voice_host: v["voice_host"].clone(),
            allow_recording: boolean(&v, "allow_recording", true),
            spectator_interaction: boolean(&v, "spectator_interaction", false),
            spectator_player_possession: boolean(&v, "spectator_player_possession", false),
            force_voice_chat: boolean(&v, "force_voice_chat", false),
            login_timeout: int(&v, "login_timeout", 10_000, 100, i32::MAX),
            broadcast_range: dbl(&v, "broadcast_range", -1.0, -1.0, f64::MAX),
            allow_pings: boolean(&v, "allow_pings", true),
            use_natives: boolean(&v, "use_natives", true),
            threaded_server_support: boolean(&v, "threaded_server_support", false),
            backwards_compatibility: boolean(&v, "backwards_compatibility", false),
        }
    }

    pub fn broadcast_range(&self, min_range: f32) -> f64 {
        let r = if self.broadcast_range < 0.0 { self.max_voice_distance + 1.0 } else { self.broadcast_range };
        r.max(min_range as f64)
    }
}

impl Translations {
    pub fn load(path: &Path) -> Self {
        let entries = [
            e!("force_voicechat_kick_message", "This server requires %s %s for voice chat",
                "Kick message for players without the voice chat mod when force_voice_chat is on",
                "%s: the mod name, then its version"),
            e!("voicechat_not_compatible_message", "Your voice chat mod doesn't match this server.\nInstall version %s of %s.",
                "Shown when a player's voice chat version can't talk to this server",
                "%s: the version, then the mod name"),
            e!("voicechat_needed_for_command_message", "This command needs %s on your client",
                "Shown when a command needs the voice chat mod on the player's own client",
                "%s: the mod name"),
            e!("player_command_message", "Only players can use this command",
                "Shown when the console or a command block runs a player-only command"),
        ];
        let header = ["Voice chat server messages".to_owned(), "Text players see from the server side of voice chat".to_owned()];
        let v = load(path, &header, &entries);
        Self {
            force_voicechat_kick_message: v["force_voicechat_kick_message"].clone(),
            voicechat_not_compatible_message: v["voicechat_not_compatible_message"].clone(),
            voicechat_needed_for_command_message: v["voicechat_needed_for_command_message"].clone(),
            player_command_message: v["player_command_message"].clone(),
        }
    }
}

/// Java's String.formatted with positional %s.
pub fn format_s(template: &str, args: &[&str]) -> String {
    let mut out = String::new();
    let mut args = args.iter();
    let mut parts = template.split("%s");
    out += parts.next().unwrap_or("");
    for p in parts {
        out += args.next().copied().unwrap_or("%s");
        out += p;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::parse_properties;

    #[test]
    fn writes_defaults_and_keeps_edits() {
        let dir = std::env::temp_dir().join(format!("svc-cfg-{}", std::process::id()));
        let path = dir.join("voicechat-server.properties");
        let _ = std::fs::remove_file(&path);
        let c = ServerConfig::load(&path);
        assert_eq!((c.port, c.max_voice_distance, c.codec), (24454, 48.0, Codec::Voip));
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("port=24454", "port=25000").replace("codec=VOIP", "codec=AUDIO")).unwrap();
        let c = ServerConfig::load(&path);
        assert_eq!((c.port, c.codec), (25000, Codec::Audio));
        assert_eq!(c.broadcast_range(1.0), 49.0);
        let p = parse_properties("# c\nserver-port=25570\nserver-ip:10.0.0.2\n");
        assert_eq!((p["server-port"].as_str(), p["server-ip"].as_str()), ("25570", "10.0.0.2"));
        let t = Translations::load(&dir.join("translations.properties"));
        assert_eq!(format_s(&t.force_voicechat_kick_message, &["A", "B"]), "This server requires A B for voice chat");
        assert!(t.voicechat_not_compatible_message.contains('\n'));
        let _ = std::fs::remove_dir_all(dir);
    }
}
