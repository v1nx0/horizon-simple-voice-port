//! `config/voicechat/voicechat-client.properties`: the keys and defaults of Simple Voice Chat's
//! client config that the client core uses, with our own comments.

use crate::props::{boolean, dbl, int, load, Entry};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::proto::VolumeCategory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Push to talk.
    Ptt,
    /// Voice activation.
    Voice,
}

/// SVC's `audio_type`: how other players' voices are placed around you.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioType {
    Normal,
    Reduced,
    Off,
}

impl AudioType {
    pub const ALL: [Self; 3] = [Self::Normal, Self::Reduced, Self::Off];
    pub fn name(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Reduced => "REDUCED",
            Self::Off => "OFF",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub path: PathBuf,
    pub voice_chat_volume: f64,
    pub voice_activation_threshold: f64,
    pub activation: Activation,
    pub voice_deactivation_delay: i32,
    pub ptt_deactivation_delay: i32,
    pub microphone: String,
    pub speaker: String,
    pub muted: bool,
    pub disabled: bool,
    /// dB, -40 (silent) to 24.
    pub microphone_gain: f64,
    pub vad: bool,
    pub denoiser: bool,
    pub hide_icons: bool,
    /// Ours: draw the icons from before they were redrawn.
    pub old_icons: bool,
    pub show_group_hud: bool,
    pub audio_type: AudioType,
    /// SVC's group HUD: your own head too, its scale, down (vertical) or across, and where;
    /// a negative position counts from the right or bottom edge.
    pub show_own_group_icon: bool,
    pub group_hud_icon_scale: f64,
    pub group_icons_vertical: bool,
    pub group_player_icon_pos: [i32; 2],
    /// SVC's `player-volumes.properties`: a multiplier per player, 0 to 4, 1 when unset.
    pub player_volumes: HashMap<Uuid, f64>,
    /// SVC's `category-volumes.properties`: a multiplier per plugin category, and `other` for
    /// sounds that are neither a player's voice nor in a category.
    pub category_volumes: HashMap<String, f64>,
    /// SVC's `offline_player_volume_adjustment`: list players with a saved volume who are offline.
    pub offline_player_volume_adjustment: bool,
    /// SVC's `username-cache.json`: names of players heard, for the offline list.
    pub usernames: HashMap<Uuid, String>,
    pub onboarding_finished: bool,
    pub automatic_gain_control: bool,
    /// Packets held before playback starts, and how many may wait for one arriving late.
    pub output_buffer_size: i32,
    pub audio_packet_threshold: i32,
    pub show_nametag_icons: bool,
    pub show_hud_icons: bool,
    /// The HUD icon's spot: negative counts from the right or bottom edge.
    pub hud_icon_pos: [i32; 2],
    pub hud_icon_scale: f64,
    pub recording_destination: String,
    pub recording_quality: i32,
    pub show_fake_players_disconnected: bool,
    /// SVC's `freecam_mode` PLAYER: hear from the player, not the camera.
    pub freecam_player: bool,
    pub mute_on_join: bool,
}

/// SVC's `VolumeConfigBase.MAX_VOLUME`.
pub const MAX_VOLUME: f64 = 4.0;

macro_rules! e {
    ($k:literal, $d:expr, $($c:literal),+) => { Entry { key: $k, default: $d.to_string(), comments: &[$($c),+] } };
}

impl ClientConfig {
    pub fn load(path: &Path) -> Self {
        let entries = [
            e!("voice_chat_volume", "1.0", "How loud other players are, 0.0 to 3.0 (1.0 is unchanged)"),
            e!("voice_activation_threshold", "-50.0", "Voice activation: the level in dB, -127.0 to 0.0, your microphone must reach to send"),
            e!("microphone_activation_type", "PTT", "PTT to talk while holding the push to talk key, or VOICE to send whenever you speak"),
            e!("voice_deactivation_delay", "25", "Voice activation: 20 ms frames to keep sending after you go quiet, 0 to 100"),
            e!("ptt_deactivation_delay", "5", "Push to talk: 20 ms frames to keep sending after you let go of the key, 0 to 100"),
            e!("microphone", "", "The microphone's device name; empty uses the system default"),
            e!("speaker", "", "The output device's name; empty uses the system default"),
            e!("muted", "true", "Whether your microphone is muted"),
            e!("disabled", "false", "Whether voice chat is turned off: you neither hear nor send"),
            e!("microphone_gain", "0.0", "Microphone boost in dB, -40.0 (silent) to 24.0"),
            e!("voice_activity_detection", "true", "Voice activation: detect speech automatically instead of using the level threshold"),
            e!("denoiser", "true", "Filter background noise from your microphone"),
            e!("hide_icons", "false", "Hide the voice chat icons on screen"),
            e!("show_group_hud", "true", "Show the members of your group on screen"),
            e!("audio_type", "NORMAL", "How voices are placed around you: NORMAL, REDUCED, or OFF for no left and right"),
            e!("show_own_group_icon", "true", "Show your own head in the group HUD"),
            e!("group_hud_icon_scale", "2.0", "How big the heads in the group HUD are"),
            e!("group_player_icon_orientation", "VERTICAL", "Group HUD heads go down (VERTICAL) or across (HORIZONTAL)"),
            e!("group_player_icon_pos_x", "4", "Group HUD position from the left; negative counts from the right"),
            e!("group_player_icon_pos_y", "4", "Group HUD position from the top; negative counts from the bottom"),
            e!("offline_player_volume_adjustment", "false", "List offline players with a saved volume in the volumes screen"),
            e!("config_version", "2", "The settings file's format version; leave it as it is"),
            e!("onboarding_finished", "false", "Whether the first-run voice chat setup has been done"),
            e!("automatic_gain_control", "true", "Even out your microphone's volume automatically"),
            e!("output_buffer_size", "5", "Packets of other players' audio held before playing, 1 to 16", "More means more delay but less crackling on a bad connection"),
            e!("audio_packet_threshold", "3", "How many packets to wait for one that arrives late or out of order, 0 to 16", "0 turns this off"),
            e!("show_nametag_icons", "true", "Show the voice chat icons next to players' names"),
            e!("show_hud_icons", "true", "Show your own voice chat status icon on screen"),
            e!("hud_icon_pos_x", "16", "Status icon position from the left; negative counts from the right"),
            e!("hud_icon_pos_y", "-16", "Status icon position from the top; negative counts from the bottom"),
            e!("hud_icon_scale", "1.0", "How big the status icon is, 0.01 to 10.0"),
            e!("recording_destination", "", "Where recordings are saved; empty uses the default folder"),
            e!("recording_quality", "2", "Recording quality, 0 (best) to 9 (smallest files)"),
            e!("run_local_server", "true", "Voice chat in singleplayer and LAN worlds you host (needs the voicechat server mod installed too)"),
            e!("java_microphone_implementation", "false", "Kept for compatibility with the Java mod's file; this client always uses the system audio API"),
            e!("macos_check_microphone_permission", "true", "Kept for compatibility with the Java mod's file; macOS asks for the microphone itself"),
            e!("show_fake_players_disconnected", "false", "Show the disconnected icon above fake players (bots without a real client)"),
            e!("use_natives", "true", "Kept for compatibility with the Java mod's file; this client has no native libraries"),
            e!("freecam_mode", "CAMERA", "With a freecam: CAMERA hears around the camera, PLAYER around your player"),
            e!("mute_on_join", "false", "Start muted every time you join a world"),
            e!("old_icons", "false", "Use the old voice chat icons instead of the new ones"),
        ];
        let v = load(path, &["Voice chat client settings".to_owned()], &entries);
        Self {
            path: path.to_owned(),
            voice_chat_volume: dbl(&v, "voice_chat_volume", 1.0, 0.0, 3.0),
            voice_activation_threshold: dbl(&v, "voice_activation_threshold", -50.0, -127.0, 0.0),
            activation: if v["microphone_activation_type"].trim() == "VOICE" { Activation::Voice } else { Activation::Ptt },
            voice_deactivation_delay: int(&v, "voice_deactivation_delay", 25, 0, 100),
            ptt_deactivation_delay: int(&v, "ptt_deactivation_delay", 5, 0, 100),
            microphone: v["microphone"].clone(),
            speaker: v["speaker"].clone(),
            muted: boolean(&v, "muted", true),
            disabled: boolean(&v, "disabled", false),
            microphone_gain: dbl(&v, "microphone_gain", 0.0, -40.0, 24.0),
            vad: boolean(&v, "voice_activity_detection", true),
            denoiser: boolean(&v, "denoiser", true),
            hide_icons: boolean(&v, "hide_icons", false),
            old_icons: boolean(&v, "old_icons", false),
            show_group_hud: boolean(&v, "show_group_hud", true),
            audio_type: AudioType::ALL.into_iter().find(|a| a.name() == v["audio_type"].trim()).unwrap_or(AudioType::Normal),
            show_own_group_icon: boolean(&v, "show_own_group_icon", true),
            group_hud_icon_scale: dbl(&v, "group_hud_icon_scale", 2.0, 0.01, 10.0),
            group_icons_vertical: v["group_player_icon_orientation"].trim() != "HORIZONTAL",
            group_player_icon_pos: ["group_player_icon_pos_x", "group_player_icon_pos_y"].map(|k| v[k].trim().parse().unwrap_or(4)),
            player_volumes: volumes(&path.with_file_name("player-volumes.properties")).into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect(),
            category_volumes: volumes(&path.with_file_name("category-volumes.properties")),
            offline_player_volume_adjustment: boolean(&v, "offline_player_volume_adjustment", false),
            usernames: parse_names(&std::fs::read_to_string(path.with_file_name("username-cache.json")).unwrap_or_default()),
            onboarding_finished: boolean(&v, "onboarding_finished", false),
            automatic_gain_control: boolean(&v, "automatic_gain_control", true),
            output_buffer_size: int(&v, "output_buffer_size", 5, 1, 16),
            audio_packet_threshold: int(&v, "audio_packet_threshold", 3, 0, 16),
            show_nametag_icons: boolean(&v, "show_nametag_icons", true),
            show_hud_icons: boolean(&v, "show_hud_icons", true),
            hud_icon_pos: [("hud_icon_pos_x", 16), ("hud_icon_pos_y", -16)].map(|(k, d)| v[k].trim().parse().unwrap_or(d)),
            hud_icon_scale: dbl(&v, "hud_icon_scale", 1.0, 0.01, 10.0),
            recording_destination: v["recording_destination"].clone(),
            recording_quality: int(&v, "recording_quality", 2, 0, 9),
            show_fake_players_disconnected: boolean(&v, "show_fake_players_disconnected", false),
            freecam_player: v["freecam_mode"].trim() == "PLAYER",
            mute_on_join: boolean(&v, "mute_on_join", false),
        }
    }

    /// Writes one value back to the file, keeping its comments.
    /// A player's volume multiplier (SVC's `PLAYER_VOLUME_CONFIG.getVolume`).
    pub fn player_volume(&self, id: Uuid) -> f64 {
        self.player_volumes.get(&id).copied().unwrap_or(1.0)
    }

    /// Saves a player's volume as SVC does: `uuid=0.000`.
    pub fn set_player_volume(&mut self, id: Uuid, volume: f64) {
        self.player_volumes.insert(id, volume);
        crate::props::set(&self.path.with_file_name("player-volumes.properties"), &id.to_string(), &format!("{volume:.3}"));
        // Keep the name, so the offline list can show this player later.
        if self.usernames.contains_key(&id) {
            self.save_names();
        }
    }

    /// A category's own multiplier, 1 when unset.
    pub fn category_volume(&self, id: &str) -> f64 {
        self.category_volumes.get(id).copied().unwrap_or(1.0)
    }

    /// SVC's `getEffectiveVolume`: a child category's volume times its parent's, at most 4.
    pub fn effective_category_volume(&self, id: &str, categories: &HashMap<String, VolumeCategory>) -> f64 {
        match crate::config::category_parent(id, categories) {
            Some(parent) => (self.category_volume(id) * self.category_volume(&parent.id)).min(MAX_VOLUME),
            None => self.category_volume(id),
        }
    }

    pub fn set_category_volume(&mut self, id: &str, volume: f64) {
        self.category_volumes.insert(id.to_owned(), volume);
        crate::props::set(&self.path.with_file_name("category-volumes.properties"), id, &format!("{volume:.3}"));
    }

    /// SVC's `UsernameCache.updateUsername`; saved (only names with a volume) when `save`.
    pub fn remember_name(&mut self, id: Uuid, name: &str, save: bool) {
        let changed = self.usernames.insert(id, name.to_owned()).as_deref() != Some(name);
        if save && changed && self.player_volumes.contains_key(&id) {
            self.save_names();
        }
    }

    pub fn save_names(&self) {
        let kept: Vec<_> = self.usernames.iter().filter(|(id, _)| self.player_volumes.contains_key(id)).collect();
        let body = kept.iter().map(|(id, n)| format!("{}:{}", json_str(&id.to_string()), json_str(n))).collect::<Vec<_>>().join(",");
        if let Err(e) = std::fs::write(self.path.with_file_name("username-cache.json"), format!("{{{body}}}")) {
            log::warn!(logger: crate::horizon::OWN_LOG, "Failed to save username cache: {e}");
        }
    }

    pub fn save(&self, key: &str, value: impl ToString) {
        crate::props::set(&self.path, key, &value.to_string());
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        crate::props::set(&self.path, "muted", &muted.to_string());
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        crate::props::set(&self.path, "disabled", &disabled.to_string());
    }
}

/// SVC's `ClientCategoryManager.getParent`: only a top-level category counts as a parent.
pub fn category_parent<'a>(id: &str, categories: &'a HashMap<String, VolumeCategory>) -> Option<&'a VolumeCategory> {
    let parent = categories.get(categories.get(id)?.parent.as_deref()?)?;
    parent.parent.is_none().then_some(parent)
}

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Reads Gson's `{"uuid":"name",...}`; anything unreadable yields what was read so far.
fn parse_names(text: &str) -> HashMap<Uuid, String> {
    let mut chars = text.chars().peekable();
    let mut strings = Vec::new();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut s = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        s.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some(c) => s.push(c),
                    None => break,
                },
                c => s.push(c),
            }
        }
        strings.push(s);
    }
    strings.chunks_exact(2).filter_map(|kv| Some((kv[0].parse().ok()?, kv[1].clone()))).collect()
}

/// A volume file's entries; bad numbers are skipped, as SVC's `VolumeConfigBase` does.
fn volumes(path: &Path) -> HashMap<String, f64> {
    let text = crate::props::read(path).unwrap_or_default();
    // Rust reads "NaN" and "inf" as numbers: a hand-edited file would make a player silent
    // (or deafening) and the quick volume wheel would save the NaN back.
    crate::props::parse_properties(&text).into_iter().filter_map(|(k, v)| Some((k, v.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_skip_non_numbers() {
        let path = std::env::temp_dir().join("vc-volumes-test.properties");
        std::fs::write(&path, "a=NaN\nb=inf\nc=-1\nd=1.500\ne=x\n").unwrap();
        let v = volumes(&path);
        assert_eq!((v.len(), v.get("d")), (1, Some(&1.5)));
    }

    #[test]
    fn username_cache_round_trips_gson_json() {
        let id = Uuid::from_u128(5);
        let text = format!("{{{}:{}}}", json_str(&id.to_string()), json_str("Al\"ex\\é"));
        assert_eq!(parse_names(&text).get(&id).map(String::as_str), Some("Al\"ex\\é"));
        assert_eq!(parse_names(r#"{"00000000-0000-0000-0000-000000000005":"A\u0041"}"#).get(&id).map(String::as_str), Some("AA"));
    }

    #[test]
    fn child_category_volume_is_scaled_by_its_parent() {
        let cat = |id: &str, parent: Option<&str>| (id.to_owned(), VolumeCategory { id: id.into(), name: id.into(), name_key: None, description: None, description_key: None, icon: None, parent: parent.map(Into::into) });
        let cats: HashMap<_, _> = [cat("radio", None), cat("music", Some("radio")), cat("deep", Some("music"))].into();
        let dir = std::env::temp_dir().join("vc-category-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = ClientConfig::load(&dir.join("voicechat-client.properties"));
        cfg.set_category_volume("radio", 3.0);
        cfg.set_category_volume("music", 2.0);
        assert_eq!(cfg.effective_category_volume("music", &cats), 4.0);
        // "deep"'s parent has a parent itself, so it doesn't count (SVC's getParent).
        assert_eq!(cfg.effective_category_volume("deep", &cats), 1.0);
        assert_eq!(ClientConfig::load(&dir.join("voicechat-client.properties")).category_volume("music"), 2.0);
    }
}
