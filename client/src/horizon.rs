//! The Horizon side of the client: keys, plugin channels, the per-tick drive of the voice
//! session, and the HUD icon.

use crate::audio::Audio;
use crate::config::ClientConfig;
use crate::screen::{Ctx, Page, Pending, Ui};
use crate::proto::{COMPATIBILITY_VERSION, ClientGroup, FromServer, InitData, PlayerState, ToServer, VolumeCategory, channel, split_host_port};
use crate::voice::{MicSettings, MicTest, Session};
use mod_api::{
    ClientChatReceivedEvent, ClientDisconnectingEvent, ClientHost, CommandEvent, ClientModifiers, ClientPacketEvent, ClientTickPreEvent, Flow, Hooks, MouseButtonPreEvent, MouseScrollingEvent, Identifier, KeyConflictContext,
    KeyRegistration, Registrar, RegistrationContext, RenderGuiPostEvent, RenderPlayerPostEvent, ScreenKeyPressedPreEvent, ScreenMouseButtonPressedPreEvent,
    ScreenCharTypedPreEvent, ScreenMouseButtonReleasedPreEvent, ScreenMouseDraggedPreEvent, ScreenMouseScrolledPreEvent,
    ScreenRenderPostEvent, ServerboundPlayPacket,
};
use std::collections::HashMap;
use std::net::ToSocketAddrs;
use uuid::Uuid;
use std::sync::atomic::Ordering::Relaxed;
use std::io::Write;
use std::sync::Mutex;

const MOD_ID: &str = "voicechat_client";
const CONFIG: &str = "config/voicechat/voicechat-client.properties";
use crate::screen::QUICK_VOLUME;
/// One wheel step of the quick volume wheel: 10%.
const QUICK_VOLUME_STEP: f64 = 0.1;

/// The player the crosshair points at, for the quick volume wheel: the one nearest the line of
/// sight (eye or chest within about half a block of it, a little more far away), up to 64 blocks.
fn aimed_at(eye: [f64; 3], yaw: f32, pitch: f32, players: impl IntoIterator<Item = (Uuid, [f64; 3])>) -> Option<Uuid> {
    let (y, p) = ((yaw as f64).to_radians(), (pitch as f64).to_radians());
    let dir = [-y.sin() * p.cos(), -p.sin(), y.cos() * p.cos()];
    let miss = |at: [f64; 3]| {
        let d = [at[0] - eye[0], at[1] - eye[1], at[2] - eye[2]];
        let along = d[0] * dir[0] + d[1] * dir[1] + d[2] * dir[2];
        let off = ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) - along * along).max(0.0).sqrt();
        (along > 0.5 && along <= 64.0 && off <= 0.7 + 0.03 * along).then_some(off)
    };
    players
        .into_iter()
        .filter_map(|(id, at)| {
            let (chest, hips) = ([at[0], at[1] - 0.7, at[2]], [at[0], at[1] - 1.2, at[2]]);
            [miss(at), miss(chest), miss(hips)].into_iter().flatten().min_by(f64::total_cmp).map(|off| (id, off))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id)
}

/// The voice chat player the quick volume wheel would change, and their name.
fn quick_volume_target(host: &dyn ClientHost, c: &mut Client) -> Option<(Uuid, String)> {
    // Held, the key stays on the first player it found until it's let go: no need to keep aiming.
    let held = held(host, QUICK_VOLUME);
    if held && !c.quick_volume_was_held {
        c.quick_volume_lock = None;
    }
    c.quick_volume_was_held = held;
    if let Some(s) = c.quick_volume_lock.and_then(|id| c.states.get(&id)).filter(|s| !s.disconnected) {
        return Some((s.uuid, s.name.clone()));
    }
    let found = aimed_target(host, c)?;
    if held {
        c.quick_volume_lock = Some(found.0);
    }
    Some(found)
}

/// The players the server shows us, by name, and their eye positions. On a server the game's
/// lookup by id (`host.player`) finds only ourselves.
fn players_near(host: &dyn ClientHost, at: [f64; 3]) -> HashMap<String, [f64; 3]> {
    let kind = host.local_player().and_then(|p| p.entity().kind(host));
    let near = host.client_session().client_level().and_then(|l| l.entities_in(host, at.map(|v| v - 512.0), at.map(|v| v + 512.0)));
    near.into_iter().flatten().filter(|e| kind.is_some() && e.kind(host) == kind).filter_map(|e| Some((e.name(host)?, e.eye_position(host)?))).collect()
}

fn aimed_target(host: &dyn ClientHost, c: &Client) -> Option<(Uuid, String)> {
    let cam = host.camera()?;
    // Our own eyes; the camera's position, if the game can't say.
    let eye = host.local_player().and_then(|p| p.entity().eye_position(host)).unwrap_or(cam.position);
    let players = c.states.values().filter(|s| Some(s.uuid) != c.own && !s.disconnected).filter_map(|s| {
        let drawn = c.seen_players.get(&s.name).filter(|(_, t)| t.elapsed() < std::time::Duration::from_millis(500)).map(|(at, _)| *at);
        Some((s.uuid, drawn.or_else(|| host.player(s.uuid.as_u128())?.entity().eye_position(host))?))
    });
    // The front view's camera faces us: aim the way we look, as the crosshair would.
    let (yaw, pitch) = if host.camera_type() == mod_api::CameraType::ThirdPersonFront { (cam.yaw + 180.0, -cam.pitch) } else { (cam.yaw, cam.pitch) };
    let id = aimed_at(eye, yaw, pitch, players)?;
    Some((id, c.states.get(&id).map(|s| s.name.clone()).unwrap_or_default()))
}

#[derive(Default)]
struct Client {
    config: Option<ClientConfig>,
    session: Option<Session>,
    audio: Option<Audio>,
    /// The secret was asked for in this world.
    requested: bool,
    /// The last secret request and how many were sent: a proxy can drop the first.
    last_request: Option<(std::time::Instant, u8)>,
    /// The compatibility version of the last request, and the one the server last answered or
    /// said it speaks: after a proxy move, ask only that one. Kept through `reset`.
    asked_version: i32,
    answered_version: Option<i32>,
    /// The speaker test playing, with its own speaker when there's no voice connection.
    test_sound: Option<(Option<Audio>, std::time::Instant)>,
    /// When we joined this world: the HUD shows "disconnected" only after SVC's 5 s start-up.
    joined_at: Option<std::time::Instant>,
    /// The server answered: it has voice chat.
    server_has_voice: bool,
    /// The server speaks protocol 20 (SVC 2.6.x, or a server that treats us as such).
    legacy: bool,
    /// SVC's debug overlay (Alt + the menu key).
    debug: bool,
    /// When the quick volume wheel last changed a volume: its popup stays a moment after.
    quick_volume_changed: Option<std::time::Instant>,
    /// Players drawn lately, by name: their eye position and when. The game can't look some
    /// players up by id (Donut SMP), but it draws them.
    seen_players: HashMap<String, ([f64; 3], std::time::Instant)>,
    /// The player list's names as drawn, rank and all, by profile name: how wide a name tag is.
    /// Read again every second.
    drawn_names: HashMap<String, mod_api::Text>,
    drawn_names_at: Option<std::time::Instant>,
    /// The player the held quick volume key stays on, and whether the key was held last frame.
    quick_volume_lock: Option<Uuid>,
    quick_volume_was_held: bool,
    /// When the quick volume wheel last logged that it found nobody.
    quick_volume_logged: Option<std::time::Instant>,
    /// The voice server's address, looked up off the game thread: a slow lookup froze the game.
    connecting: Option<std::sync::mpsc::Receiver<(InitData, std::net::SocketAddr)>>,
    /// The window had focus last tick.
    was_focused: bool,
    /// The voice connection dropped: joining voice again isn't joining a world.
    dropped: bool,
    /// Our muted/disabled state went to the server since connecting.
    state_sent: bool,
    /// The toggle keys' state last tick: a toggle fires once per press, not per auto-repeat.
    keys_down: [bool; 3],
    /// The voice chat menu or settings, while our mod screen is open.
    ui: Option<Ui>,
    /// The server's groups and every player's voice state (SVC's group and state managers).
    groups: HashMap<Uuid, ClientGroup>,
    states: HashMap<Uuid, PlayerState>,
    group: Option<Uuid>,
    own: Option<Uuid>,
    groups_enabled: bool,
    /// Plugin volume categories the server announced (SVC's `ClientCategoryManager`).
    categories: HashMap<String, VolumeCategory>,
    /// The settings' mic test while there's no voice connection, with its own audio devices.
    mic_test: Option<(MicTest, Audio)>,
    /// A stopped recording still being written: its folder, and the writer's answer.
    saving: Option<(std::path::PathBuf, std::sync::mpsc::Receiver<Result<(), String>>)>,
    /// Folders of saved recordings; the chat link opens one by its index, never a path from chat.
    recordings: Vec<std::path::PathBuf>,
}

impl Client {
    /// SVC's `ClientVoicechat.setRecording`, flipped.
    fn toggle_recording(&mut self, host: &mut dyn ClientHost) {
        let (destination, quality) = { let c = self.config(host); (c.recording_destination.clone(), c.recording_quality as u8) };
        let Some(s) = &self.session else { return };
        let mut slot = s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = slot.take() {
            drop(slot);
            overlay_coloured(host, "message.voicechat.recording_stopped", "dark_red");
            let text = mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.processing_recording_session", &[]));
            chat(host, text);
            self.saving = Some((r.dir.clone(), r.finish()));
        } else if !s.init.allow_recording {
            drop(slot);
            overlay(host, "message.voicechat.recording_disabled");
        } else {
            match crate::record::Recorder::start(&host.instance_dir(), &destination, quality) {
                Ok(r) => {
                    *slot = Some(r);
                    drop(slot);
                    overlay_coloured(host, "message.voicechat.recording_started", "dark_red");
                }
                Err(e) => {
                    drop(slot);
                    let text = mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.save_session_failed", &[&e.to_string()]));
                    chat(host, text);
                }
            }
        }
    }

    /// Keeps the recording's player names current, and reports a finished save.
    fn poll_recording(&mut self, host: &mut dyn ClientHost) {
        if let Some(r) = self.session.as_ref().and_then(|s| s.shared.recorder.lock().ok()).as_deref().and_then(Option::as_ref) {
            let mut names = r.names.lock().unwrap_or_else(|e| e.into_inner());
            for s in self.states.values() {
                names.entry(s.uuid).or_insert_with(|| s.name.clone());
            }
        }
        let Some((dir, rx)) = &self.saving else { return };
        let msg = match rx.try_recv() {
            Ok(Ok(())) => {
                let path = dir.display().to_string();
                let mut style = mod_api::text::TextStyle::default();
                style.color = Some("gray".into());
                style.underlined = Some(true);
                self.recordings.push(dir.clone());
                style.click = Some(mod_api::text::TextClick::RunCommand(format!("/{OPEN_RECORDING} {}", self.recordings.len() - 1)));
                // `.map(TextHover::Text)`, not `TextHover::Text(..)`: the launcher's fit check reads the call as building the game's `Text`,
                // and refuses the mod on newer games. Our own types avoid the names Text, Reader, Button and Overlay for the same reason.
                style.hover = Some(Box::new(mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.open_folder", &[])))).map(mod_api::text::TextHover::Text);
                let template = crate::screen::tr(&*host, "message.voicechat.save_session", &[]);
                let (before, after) = template.split_once("%s").unwrap_or((&template, ""));
                mod_api::Text::literal(before.to_owned()).append(mod_api::Text::literal(path).with_style(style)).append(mod_api::Text::literal(after.to_owned()))
            }
            Ok(Err(e)) => mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.save_session_failed", &[&e])),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.save_session_failed", &["?"])),
        };
        self.saving = None;
        chat(host, msg);
    }

    fn stop(&mut self) {
        self.audio = None;
        self.connecting = None;
        if let Some(s) = self.session.take() {
            // The connection ends the recording: save it, and say where as if stopped by hand.
            if let Some(r) = s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).take() {
                self.saving = Some((r.dir.clone(), r.finish()));
            }
            s.close();
        }
        self.state_sent = false;
    }
    fn reset(&mut self) {
        self.stop();
        self.dropped = false;
        self.requested = false;
        self.last_request = None;
        self.joined_at = None;
        self.server_has_voice = false;
        self.legacy = false;
        self.seen_players.clear();
        self.groups.clear();
        self.states.clear();
        self.group = None;
        self.own = None;
        self.groups_enabled = false;
        self.categories.clear();
    }

    /// The voice server went silent: start over, but it still has us in our group.
    fn timed_out(&mut self) {
        let group = self.group;
        self.reset();
        self.group = group;
        self.dropped = true;
    }

    /// `mute_on_join`, but not for a voice connection that only dropped and came back.
    fn mute_on_join(&mut self) {
        let dropped = std::mem::take(&mut self.dropped);
        if let Some(cfg) = self.config.as_mut().filter(|c| c.mute_on_join && !dropped) {
            cfg.set_muted(true);
        }
    }

    /// Connects once the voice server's address is known.
    fn poll_connecting(&mut self) {
        let Some(rx) = &self.connecting else { return };
        let found = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            found => found.ok(),
        };
        self.connecting = None;
        let (Some((init, addr)), Some(mic)) = (found, self.mic_settings()) else { return };
        log::info!(logger: crate::horizon::OWN_LOG, "Connecting to the voice server at {addr}");
        match Session::connect(init, addr, mic) {
            Ok(s) => {
                let cfg = self.config.as_ref().expect("mic_settings read it");
                self.audio = Some(Audio::start(&cfg.microphone, &cfg.speaker, Some(s.mic_sender()), s.mixer.clone()));
                self.session = Some(s);
            }
            Err(e) => log::error!(logger: crate::horizon::OWN_LOG, "Voice connection failed: {e}"),
        }
    }

    /// An SVC 2.6.x server doesn't send us our own state: put ourselves in the group so the
    /// group screen and HUD show our head. A state from the server replaces this one.
    fn set_group(&mut self, group: Option<Uuid>) {
        self.group = group;
        if let Some(own) = self.own {
            // Empty when no server has sent it yet: `name_own` fills it on the next tick.
            let name = self.config.as_ref().and_then(|c| c.usernames.get(&own)).cloned().unwrap_or_default();
            let s = self.states.entry(own).or_insert_with(|| PlayerState { disconnected: false, ..PlayerState::default_disconnected(own, &name) });
            s.group = group;
        }
    }

    /// Puts our name in our own state where no server sent it.
    fn name_own(&mut self, name: impl FnOnce() -> Option<String>) {
        if let Some(s) = self.own.and_then(|own| self.states.get_mut(&own)).filter(|s| s.name.is_empty()) {
            s.name = name().unwrap_or_default();
        }
    }

    /// The secret says who we are. The states came just before it, ours with the group the
    /// server has us in (after a reconnect it sends no `joined_group`).
    fn set_own(&mut self, own: Uuid) {
        self.own = Some(own);
        self.group = self.states.get(&own).map_or(self.group, |s| s.group);
        if self.group.is_some() {
            self.set_group(self.group);
        }
    }

    /// SVC's `canEnable`: connected, with a speaker.
    fn can_enable(&self) -> bool {
        self.config.as_ref().is_some_and(|c| c.onboarding_finished) && self.session.is_some() && self.audio.as_ref().is_some_and(Audio::speaker_ok)
    }

    /// SVC's `applyForcedState`: a server-forced mute or deafen becomes our own setting too.
    fn apply_forced_state(&mut self, host: &dyn ClientHost) -> bool {
        let Some(own) = self.own.and_then(|id| self.states.get(&id)).cloned() else { return false };
        let cfg = self.config(host);
        let mut changed = false;
        if own.force_muted && !cfg.muted {
            cfg.set_muted(true);
            changed = true;
        }
        if own.force_disabled && !cfg.disabled {
            cfg.set_disabled(true);
            changed = true;
        }
        changed
    }

    /// The screens' view of the client, while a screen is open and the config loaded.
    fn ctx(&mut self) -> Option<(&mut Ui, Ctx<'_>)> {
        let can_enable = self.can_enable();
        let Client { ui: Some(ui), config: Some(cfg), session, groups, states, group, own, groups_enabled, categories, mic_test, .. } = self else { return None };
        let test = mic_test.as_ref().map(|(t, _)| &*t.shared);
        Some((ui, Ctx { cfg, session: session.as_ref(), groups, states, group: *group, own: *own, groups_enabled: *groups_enabled, categories, test, can_enable }))
    }

    fn restart_audio(&mut self) {
        // A mic test with no voice connection has devices of its own: the new ones too.
        if self.mic_test.take().is_some() {
            self.mic_test = start_mic_test(self);
        }
        let (Some(s), Some(cfg)) = (&self.session, &self.config) else { return };
        self.audio = None;
        self.audio = Some(Audio::start(&cfg.microphone, &cfg.speaker, Some(s.mic_sender()), s.mixer.clone()));
    }
    fn config(&mut self, host: &dyn ClientHost) -> &mut ClientConfig {
        self.config.get_or_insert_with(|| ClientConfig::load(&host.instance_dir().join(CONFIG)))
    }
    fn mic_settings(&self) -> Option<MicSettings> {
        let c = self.config.as_ref()?;
        Some(MicSettings {
            muted: c.muted,
            // SVC's `isDisabled`: off until the first-run setup is done.
            disabled: c.disabled || !c.onboarding_finished,
            activation: c.activation,
            threshold_db: c.voice_activation_threshold,
            voice_deactivation_delay: c.voice_deactivation_delay,
            ptt_deactivation_delay: c.ptt_deactivation_delay,
            gain_db: c.microphone_gain,
            output_buffer: c.output_buffer_size as usize,
            packet_threshold: c.audio_packet_threshold as usize,
            denoise: c.denoiser,
            vad: c.vad,
            agc: c.automatic_gain_control,
        })
    }
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

fn with_client<R>(f: impl FnOnce(&mut Client) -> R) -> R {
    f(CLIENT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Client::default))
}

/// SVC's `MicTestButton` with no connection: a microphone thread and speaker of its own.
fn start_mic_test(c: &mut Client) -> Option<(MicTest, Audio)> {
    let (mic, cfg) = (c.mic_settings()?, c.config.as_ref()?);
    let test = MicTest::start(mic).map_err(|e| log::error!(logger: crate::horizon::OWN_LOG, "Microphone testing error: {e}")).ok()?;
    let audio = Audio::start(&cfg.microphone, &cfg.speaker, Some(test.mic_sender()), test.mixer.clone());
    log::info!(logger: crate::horizon::OWN_LOG, "Mic test audio channel opened");
    Some((test, audio))
}

/// A raw plugin-channel message, as a vanilla `custom_payload` packet: SVC's channels are plain
/// plugin channels on any server (Paper, Fabric or Horizon), not Horizon-negotiated payloads.
const SECRET_TRIES: u8 = 6;
const SECRET_RETRY: std::time::Duration = std::time::Duration::from_secs(5);
/// The protocols we speak, newest first: SVC 2.7, 2.6.x, 2.5.x, 2.4.x.
const PROTOCOLS: [i32; 4] = [COMPATIBILITY_VERSION, 20, 18, 17];

/// The protocol of an SVC version as its "incompatible" message names it: "2.6.x",
/// "2.5.30" (Bukkit) or "1.20.4-2.4.32" (mods).
fn protocol_of(version: &str) -> Option<i32> {
    let mut parts = version.rsplit('-').next()?.split('.');
    match (parts.next()?, parts.next()?) {
        ("2", "7") => Some(COMPATIBILITY_VERSION),
        ("2", "6") => Some(20),
        ("2", "5") => Some(18),
        ("2", "4") => Some(17),
        _ => None,
    }
}

/// Channels only SVC 2.4.x to 2.6.x servers use.
const LEGACY_CHANNELS: [&str; 3] = [channel::PLAYER_STATE_V18, channel::PLAYER_STATES_V18, LEGACY_UPDATE_STATE];
const LEGACY_UPDATE_STATE: &str = "voicechat:update_state";

/// Tells the server which channels we listen on (as Fabric and Paper clients do), then asks for the secret.
fn request_secret(host: &mut dyn ClientHost, c: &mut Client, n: u8) {
    // Older Bukkit servers send only on channels the client registered.
    let names: Vec<&str> = channel::TO_SERVER.iter().chain(channel::TO_CLIENT.iter()).chain(LEGACY_CHANNELS.iter()).copied().collect();
    send_raw(host, "minecraft:register", names.join("\0").as_bytes());
    // An older server answers 21 with "incompatible" naming its version, and the chat hook
    // switches to that one. Without that, the first try asks as 21, every later one as 20
    // (SVC 2.6.x, the most common), never back. The server makes one secret per stay and
    // ignores later requests, and SVC's proxy reads that secret by the version last asked: a 21
    // passing the proxy before a slow secret makes the proxy drop it, and voice never comes.
    let version = c.answered_version.unwrap_or(if n == 1 { COMPATIBILITY_VERSION } else { 20 });
    c.asked_version = version;
    send(host, &ToServer::RequestSecret { compatibility_version: version });
    c.last_request = Some((std::time::Instant::now(), n));
    log::info!(logger: crate::horizon::OWN_LOG, "Asked the server for the voice chat secret ({n}/{SECRET_TRIES}, compatibility version {version})");
}

fn send_raw(host: &mut dyn ClientHost, channel: &str, data: &[u8]) {
    let mut body = crate::proto::Writer::default();
    body.utf(channel, 32767).raw(data);
    let Ok(id) = Identifier::parse("minecraft:custom_payload") else { return };
    if let Err(e) = host.send_packet(ServerboundPlayPacket::new(id, body.0)) {
        log::warn!(logger: crate::horizon::OWN_LOG, "{channel} not sent: {e:?}");
    }
}

/// SVC's PTTKeyHandler: the bound key's raw state, so push to talk works with a screen open
/// (the inventory, the settings' mic test).
fn held(host: &dyn ClientHost, id: &str) -> bool {
    match host.mod_key(MOD_ID, id) {
        Some((key, _)) if key.starts_with("key.keyboard.") => key != "key.keyboard.unknown" && host.is_key_down(&key),
        // `key.mouse.5` is GLFW button 4: its raw state from `mouse_button_pre`, which sees
        // presses over the inventory and other screens too.
        Some((key, _)) if key.starts_with("key.mouse.") => {
            let button = key["key.mouse.".len()..].parse::<u32>().ok().and_then(|n| n.checked_sub(1)).filter(|b| *b < 32);
            button.is_some_and(|b| MOUSE_DOWN.load(Relaxed) & (1 << b) != 0) || host.is_down(MOD_ID, id)
        }
        _ => host.is_down(MOD_ID, id),
    }
}

/// The mouse buttons held now, one bit per GLFW button.
static MOUSE_DOWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Shows a folder in the system's file manager.
fn open_folder(dir: &std::path::Path) {
    // Only folders: given a file, the file manager would open (or run) it.
    if !dir.is_dir() {
        return;
    }
    let opener = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    if let Err(e) = std::process::Command::new(opener).arg(dir).spawn() {
        log::warn!(logger: crate::horizon::OWN_LOG, "Can't open {}: {e}", dir.display());
    }
}

const OPEN_RECORDING: &str = "voicechat_open_recording";

/// A message over the hotbar, as SVC's `sendOverlayMessage`.
fn overlay(host: &mut dyn ClientHost, key: &str) {
    overlay_coloured(host, key, "white");
}

fn overlay_coloured(host: &mut dyn ClientHost, key: &str, colour: &str) {
    let text = crate::screen::tr(&*host, key, &[]);
    let _ = host.show_action_bar(crate::screen::coloured(text, colour));
}

/// SVC's `ChatUtils.sendModErrorMessage`: "[Voice Chat] <red message>", the cause on hover.
fn chat_error(host: &mut dyn ClientHost, key: &str, detail: &str) {
    let mut style = mod_api::text::TextStyle::default();
    style.color = Some("red".into());
    if !detail.is_empty() {
        style.hover = Some(Box::new(crate::screen::coloured(detail.to_owned(), "red"))).map(mod_api::text::TextHover::Text);
    }
    let msg = mod_api::Text::literal(crate::screen::tr(&*host, key, &[])).with_style(style);
    chat(host, crate::screen::coloured("[Voice Chat]", "green").append(mod_api::Text::literal(" ")).append(msg));
}

/// SVC's `ChatUtils.sendPlayerMessage`: a client-side chat line.
fn chat(host: &mut dyn ClientHost, msg: mod_api::Text) {
    let _ = host.chat_line(msg);
}

fn send(host: &mut dyn ClientHost, p: &ToServer) {
    send_raw(host, p.channel(), &p.encode());
}

/// Runs `f` on the open voice chat screen, if our mod screen is the one open.
fn with_ui<R>(host: &dyn ClientHost, f: impl FnOnce(&mut Ui, &mut Ctx) -> R) -> Option<R> {
    if host.mod_screen() != Some(MOD_ID) {
        return None;
    }
    with_client(|c| c.ctx().map(|(ui, mut ctx)| f(ui, &mut ctx)))
}

// ---------------------------------------------------------------- logging

/// Named in every log call: with the server mod in the same game the two share one `log` crate, and
/// the server's logger may be the global one. The global is only for `props.rs`, shared with the server.
pub(crate) const OWN_LOG: StderrLogger = StderrLogger;
pub(crate) struct StderrLogger;

/// `logs/voicechat_client.log` in the instance: a client mod has no game-log call, and with no
/// server mod in the build stderr is all there is.
static LOG_FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn open_log_file(host: &dyn ClientHost) {
    let mut file = LOG_FILE.lock().unwrap_or_else(|e| e.into_inner());
    if file.is_none() {
        let dir = host.instance_dir().join("logs");
        *file = std::fs::create_dir_all(&dir).and_then(|()| std::fs::File::create(dir.join("voicechat_client.log"))).ok();
    }
}

impl log::Log for StderrLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) && r.target().starts_with("mod_voicechat_client") {
            // Not eprintln!: it panics when the launcher stops reading the game's stderr, and a
            // panic here takes the game down.
            let _ = writeln!(std::io::stderr(), "[voicechat] {}: {}", r.level(), r.args());
            if let Some(f) = LOG_FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let (h, m, sec) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
                let _ = writeln!(f, "[{h:02}:{m:02}:{sec:02} UTC] {}: {}", r.level(), r.args());
            }
        }
    }
    fn flush(&self) {}
}

// ---------------------------------------------------------------- the secret

/// SVC's OnboardingManager: once the server turns out to have voice chat, point at the menu
/// key until set up.
fn set_up_hint(host: &mut dyn ClientHost) {
    let key = host.mod_key(MOD_ID, "voice_chat").map_or_else(|| "key.keyboard.unknown".to_owned(), |k| k.0);
    let name = crate::screen::key_name(host, &key);
    let mut style = mod_api::text::TextStyle::default();
    style.bold = Some(true);
    style.underlined = Some(true);
    let template = crate::screen::tr(host, "message.voicechat.set_up", &[]);
    let (before, after) = template.split_once("%s").unwrap_or((&template, ""));
    let line = crate::screen::coloured("[Voice Chat]", "green")
        .append(mod_api::Text::literal(format!(" {before}")))
        .append(mod_api::Text::literal(name).with_style(style))
        .append(mod_api::Text::literal(after));
    let _ = host.chat_line(line);
}

/// `voicechat:secret`: the server has voice chat; open the UDP session to it.
fn on_secret(host: &mut dyn ClientHost, data: &[u8]) {
    let Ok(mut init) = InitData::decode(data) else { return log::warn!(logger: crate::horizon::OWN_LOG, "Unreadable voice chat secret packet ({} bytes)", data.len()) };
    let asked = with_client(|c| c.asked_version);
    init.cbc = init.legacy && asked < 20;
    init.no_channel_ids = init.legacy && asked < 18;
    log::info!(logger: crate::horizon::OWN_LOG, "Got the voice chat secret: voice server port {} (protocol {})", init.server_port, if init.legacy { asked.min(20) } else { COMPATIBILITY_VERSION });
    let game_host = host.client_session().client_server().and_then(|s| s.address).unwrap_or_else(|| "127.0.0.1".into());
    let (voice_host, port) = init.voice_address(split_host_port(&game_host).0);
    with_client(|c| {
        c.stop();
        // An offline mic test would hold the microphone alongside the new connection.
        c.mic_test = None;
        c.server_has_voice = true;
        // The layout says 21 or older; a late answer to an earlier 21 request can follow a 20 one.
        c.answered_version = Some(if init.legacy { c.asked_version.min(20) } else { COMPATIBILITY_VERSION });
        c.legacy = init.legacy;
        if !init.legacy {
            // Our retry as 20 went unused: this server's packets are in 21's format.
            c.asked_version = COMPATIBILITY_VERSION;
        }
        c.joined_at.get_or_insert_with(std::time::Instant::now);
        c.set_own(init.player_uuid);
        c.groups_enabled = init.groups_enabled;
        if !c.config(host).onboarding_finished {
            set_up_hint(host);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        c.connecting = Some(rx);
        let lookup = move || match (voice_host.as_str(), port).to_socket_addrs().map(|mut a| a.next()) {
            Ok(Some(addr)) => drop(tx.send((init, addr))),
            _ => log::error!(logger: crate::horizon::OWN_LOG, "Can't resolve the voice server {voice_host}:{port}"),
        };
        if let Err(e) = std::thread::Builder::new().name("VoiceChatLookup".into()).spawn(lookup) {
            log::error!(logger: crate::horizon::OWN_LOG, "Voice connection failed: {e}");
        }
    });
}

// ---------------------------------------------------------------- HUD

/// SVC's HUD icon, in its order: our own 16x16 icons in `assets/voicechat_client/textures/gui/sprites/hud/`.
fn icon(c: &Client) -> Option<&'static str> {
    let cfg = c.config.as_ref().filter(|c| c.onboarding_finished)?;
    let joined = c.joined_at?;
    let s = c.session.as_ref().filter(|s| s.is_connected());
    let own = c.own.and_then(|id| c.states.get(&id));
    let (force_muted, force_disabled) = own.map_or((false, false), |o| (o.force_muted, o.force_disabled));
    Some(match s {
        // Not connected (no voice on this server, or it dropped): after the start-up grace.
        None if joined.elapsed() < std::time::Duration::from_secs(5) => return None,
        None => "disconnected",
        Some(_) if force_disabled => "speaker_forced_off",
        Some(_) if cfg.disabled => "speaker_off",
        Some(_) if force_muted => "microphone_forced_off",
        Some(_) if cfg.muted => "microphone_off",
        Some(s) if s.shared.talking.load(Relaxed) => {
            if s.shared.whispering.load(Relaxed) { "whisper" } else { "microphone" }
        }
        Some(_) => return None,
    })
}

// ---------------------------------------------------------------- hooks

#[derive(Default)]
struct VoicechatClientMod;

#[mod_api::horizon_mod]
impl Hooks for VoicechatClientMod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        if log::set_logger(&StderrLogger).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
        // SVC's keys and defaults: push to talk and whisper start unbound.
        for (id, key) in [
            ("push_to_talk", "key.keyboard.unknown"),
            ("whisper", "key.keyboard.unknown"),
            ("mute_microphone", "key.keyboard.m"),
            ("disable_voice_chat", "key.keyboard.n"),
            ("hide_icons", "key.keyboard.h"),
            ("voice_chat", "key.keyboard.v"),
            ("voice_chat_settings", "key.keyboard.unknown"),
            ("voice_chat_group", "key.keyboard.unknown"),
            ("voice_chat_adjust_volumes", "key.keyboard.unknown"),
            ("voice_chat_toggle_recording", "key.keyboard.unknown"),
            // Ours, not SVC's: hold and scroll while looking at a player to set their volume.
            (QUICK_VOLUME, "key.keyboard.left.alt"),
        ] {
            r.register_key_mapping(
                KeyRegistration::new(id, key).label(&format!("key.{id}")).modifiers(ClientModifiers::default()).category("key.category.voicechat.voicechat").context(KeyConflictContext::InGame),
            );
        }
    }

    /// The saved-recording chat link: opens that folder in the file manager (SVC's `OpenFile` click).
    fn command(&self, _: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        let Some(index) = event.command.strip_prefix(OPEN_RECORDING).and_then(|i| i.trim().parse::<usize>().ok()) else { return Flow::Continue };
        if let Some(dir) = with_client(|c| c.recordings.get(index).cloned()) {
            open_folder(&dir);
        }
        Flow::Cancel
    }

    /// The quick volume wheel: with its key held, the wheel sets the looked-at player's volume
    /// instead of moving the hotbar.
    fn mouse_scrolling(&self, host: &mut dyn ClientHost, event: &mut MouseScrollingEvent) -> Flow {
        let steps = event.accumulated[1];
        // With a screen open (a chest, chat) the wheel is the screen's.
        if steps == 0 || !held(&*host, QUICK_VOLUME) || host.current_screen().is_some() {
            return Flow::Continue;
        }
        with_client(|c| {
            let Some((id, _)) = quick_volume_target(&*host, c) else {
                if c.quick_volume_logged.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(5)) {
                    c.quick_volume_logged = Some(std::time::Instant::now());
                    let drawn = c.seen_players.values().filter(|(_, t)| t.elapsed() < std::time::Duration::from_millis(500)).count();
                    // No names or positions: logs get shared, and positions give bases away.
                    log::info!(logger: crate::horizon::OWN_LOG, "Quick volume: no voice chat player in the crosshair ({} with voice chat, {drawn} drawn)", c.states.len().saturating_sub(1));
                }
                return None;
            };
            let cfg = c.config(&*host);
            let volume = ((cfg.player_volume(id) + steps as f64 * QUICK_VOLUME_STEP).clamp(0.0, crate::config::MAX_VOLUME) * 10.0).round() / 10.0;
            cfg.set_player_volume(id, volume);
            c.quick_volume_changed = Some(std::time::Instant::now());
            Some(())
        });
        // Held, the wheel is ours even with nobody in sight: no hotbar slot changes by mistake.
        Flow::Cancel
    }

    fn mouse_button_pre(&self, _: &mut dyn ClientHost, event: &mut MouseButtonPreEvent) -> Flow {
        if let Ok(b @ 0..32) = u32::try_from(event.button) {
            if event.pressed {
                MOUSE_DOWN.fetch_or(1 << b, Relaxed);
            } else {
                MOUSE_DOWN.fetch_and(!(1 << b), Relaxed);
            }
        }
        Flow::Continue
    }

    fn client_packet(&self, host: &mut dyn ClientHost, event: &mut ClientPacketEvent<'_>) {
        // A proxy (Velocity, BungeeCord) moved us to another game server: the game logs in
        // again, and the new voice server doesn't know our old secret. Start over, as SVC does
        // when Fabric's join event fires on that login. Servers also re-announce their
        // channels without moving us (Donut SMP about once a minute), so that is no sign.
        if event.packet.custom_payload.is_none() {
            if event.packet.id.namespace() == "minecraft" && event.packet.id.path() == "login" {
                with_client(|c| {
                    if c.requested {
                        log::info!(logger: crate::horizon::OWN_LOG, "Moved to another server behind the proxy: asking for voice chat again");
                        c.reset();
                    }
                });
            }
            return;
        }
        let Some(p) = &event.packet.custom_payload else { return };
        if p.channel == "minecraft:register" {
            let names = String::from_utf8_lossy(&p.data);
            let voice = names.split('\0').filter(|n| n.starts_with("voicechat:")).count();
            log::debug!(logger: crate::horizon::OWN_LOG, "The server listens on {voice} voice chat channels");
        }
        if p.channel == channel::SECRET {
            return on_secret(host, &p.data);
        }
        if !channel::TO_CLIENT.contains(&p.channel.as_str()) && !LEGACY_CHANNELS.contains(&p.channel.as_str()) {
            if p.channel.starts_with("voicechat:") {
                log::info!(logger: crate::horizon::OWN_LOG, "Ignored {} packet ({} bytes)", p.channel, p.data.len());
            }
            return;
        }
        // After the secret, its format says the version. Before it, the server sends states, groups
        // and categories in the version it accepted, which is the one asked, except that some 2.6
        // servers (Donut SMP) accept a request as 21 and still send 2.6's format, and a slow one
        // answers our first request, as 21, after we retried as 20.
        let version = with_client(|c| match (c.legacy, c.asked_version) {
            (true, _) => c.answered_version.unwrap_or(20).min(20),
            (false, 0) => COMPATIBILITY_VERSION,
            (false, asked) => asked,
        });
        let msg = match FromServer::decode_either(&p.channel, &p.data, version) {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(_) => {
                // Once per channel; a busy server sends hundreds. Only the size: they carry names.
                static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                if !seen.contains(&p.channel) {
                    seen.push(p.channel.clone());
                    log::warn!(logger: crate::horizon::OWN_LOG, "Unreadable {} packet ({} bytes)", p.channel, p.data.len());
                }
                return;
            }
        };
        let wrong_password = with_client(|c| match msg {
            FromServer::PlayerState(s) => {
                if Some(s.uuid) == c.own {
                    log::info!(logger: crate::horizon::OWN_LOG, "The server says we are: disabled {}, muted {}, group {:?}", s.disabled_or_force_disabled(), s.muted || s.force_muted, s.group);
                }
                c.config(host).remember_name(s.uuid, &s.name, true);
                if s.disconnected {
                    if let Some(session) = &c.session {
                        session.close_channel(s.uuid);
                    }
                }
                c.states.insert(s.uuid, s);
                if c.apply_forced_state(host) {
                    c.state_sent = false;
                }
                None
            }
            FromServer::PlayerStates(all) => {
                let cfg = c.config(host);
                for s in &all {
                    cfg.remember_name(s.uuid, &s.name, false);
                }
                cfg.save_names();
                // SVC applies forced mute and deafen from a single state, not the full list.
                c.states = all.into_iter().map(|s| (s.uuid, s)).collect();
                None
            }
            FromServer::AddCategory(cat) => {
                log::debug!(logger: crate::horizon::OWN_LOG, "Added category {}", cat.id);
                c.categories.insert(cat.id.clone(), cat);
                None
            }
            FromServer::RemoveCategory(id) => {
                c.categories.remove(&id);
                None
            }
            FromServer::RemovePlayerState(id) => {
                c.states.remove(&id);
                None
            }
            FromServer::AddGroup(g) => {
                c.groups.insert(g.id, g);
                None
            }
            FromServer::RemoveGroup(id) => {
                c.groups.remove(&id);
                None
            }
            FromServer::JoinedGroup { group, wrong_password } => {
                if !wrong_password {
                    c.set_group(group);
                    let known = group.is_some_and(|g| c.groups.contains_key(&g));
                    if let Some(ui) = &mut c.ui {
                        ui.joined(group, known);
                    }
                }
                if wrong_password { Some(c.ui.as_ref().is_some_and(Ui::closes_on_wrong_password)) } else { None }
            }
        });
        if let Some(close) = wrong_password {
            // SVC closes the join, create and password screens, and says so over the hotbar in dark red.
            if close {
                host.mod_screen_close(MOD_ID);
            }
            let text = crate::screen::tr(&*host, "message.voicechat.wrong_password", &[]);
            let _ = host.show_action_bar(crate::screen::coloured(text, "dark_red"));
        }
    }

    fn client_tick_pre(&self, host: &mut dyn ClientHost, _: &mut ClientTickPreEvent) {
        with_client(|c| {
            if host.local_player().is_none() {
                if c.requested {
                    c.reset();
                }
                return;
            }
            crate::screen::OLD_ICONS.store(c.config(host).old_icons, Relaxed);
            c.poll_connecting();
            c.name_own(|| host.local_player()?.entity().name(&*host));
            if c.drawn_names_at.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(1)) {
                c.drawn_names_at = Some(std::time::Instant::now());
                c.drawn_names = host.client_session().client_tab_list().map(|l| l.entries.into_iter().map(|e| (e.name, e.display)).collect()).unwrap_or_default();
            }
            // A mouse button let go over another window is never reported: it would hold push to talk.
            let focused = host.window_focused();
            if std::mem::replace(&mut c.was_focused, focused) && !focused {
                MOUSE_DOWN.store(0, Relaxed);
            }
            if !c.requested {
                open_log_file(host);
                let address = host.client_session().client_server().and_then(|s| s.address).unwrap_or_default();
                log::info!(logger: crate::horizon::OWN_LOG, "Joined {}", if address.is_empty() { "a world" } else { &address });
                c.requested = true;
                // In this window's own world the icons wait for the voice server's secret: the
                // server mod runs there only when installed with run_local_server on.
                let integrated = host.client_session().client_server().is_some_and(|s| s.integrated_local);
                c.joined_at = (!integrated).then(std::time::Instant::now);
                c.mute_on_join();
                request_secret(host, c, 1);
            } else if let Some((_, n)) = c.last_request.filter(|(at, n)| !c.server_has_voice && *n < SECRET_TRIES && at.elapsed() >= SECRET_RETRY) {
                // A proxy (Velocity, BungeeCord) may still be moving us to the game server when the
                // first request goes out, and the answer never comes: ask again a few times.
                request_secret(host, c, n + 1);
            }
            for (key, detail) in std::mem::take(&mut *crate::audio::ERRORS.lock().unwrap_or_else(|e| e.into_inner())) {
                chat_error(host, key, &detail);
            }
            let mut changed = false;
            // Clicks also count auto-repeats; a press counts once, a tap shorter than a tick included.
            let keys = ["mute_microphone", "disable_voice_chat", "hide_icons"].map(|id| {
                let mut clicked = false;
                while host.consume_click(MOD_ID, id) {
                    clicked = true;
                }
                (clicked, host.is_down(MOD_ID, id))
            });
            // SVC's KeyEvents while onboarding: any voice chat key opens the setup, nothing else.
            let onboarding = !c.config(host).onboarding_finished;
            if onboarding {
                let mut any = keys.iter().any(|k| k.0);
                for id in ["push_to_talk", "whisper", "voice_chat", "voice_chat_settings", "voice_chat_group", "voice_chat_adjust_volumes", "voice_chat_toggle_recording"] {
                    while host.consume_click(MOD_ID, id) {
                        any = true;
                    }
                }
                if any && c.ui.is_none() && host.mod_screen_open(MOD_ID) {
                    c.ui = Some(Ui::new(Page::Onboarding(crate::screen::Step::Intro)));
                }
            }
            let [mute, disable, hide] = [0, 1, 2].map(|i| (keys[i].0 || keys[i].1) && !c.keys_down[i] && !onboarding);
            c.keys_down = keys.map(|k| k.1);
            // SVC's KeyEvents: a forced mute or deafen can't be toggled, and says so.
            let (force_muted, force_disabled) = c.own.and_then(|id| c.states.get(&id)).map_or((false, false), |s| (s.force_muted, s.force_disabled));
            if mute && force_muted {
                overlay(host, "message.voicechat.mute.forced");
            } else if mute {
                let cfg = c.config(host);
                cfg.set_muted(!cfg.muted);
                changed = true;
            }
            if disable && force_disabled {
                overlay(host, "message.voicechat.disable.forced");
            } else if disable {
                let cfg = c.config(host);
                cfg.set_disabled(!cfg.disabled);
                changed = true;
            }
            if hide {
                let cfg = c.config(host);
                cfg.hide_icons = !cfg.hide_icons;
                cfg.save("hide_icons", cfg.hide_icons);
                let hidden = cfg.hide_icons;
                overlay(host, if hidden { "message.voicechat.icons_hidden" } else { "message.voicechat.icons_visible" });
            }
            let connected = c.session.as_ref().is_some_and(|s| s.is_connected());
            for id in ["push_to_talk", "whisper"] {
                let mut clicked = false;
                while host.consume_click(MOD_ID, id) {
                    clicked = true;
                }
                if clicked && !connected {
                    overlay(host, "message.voicechat.voice_chat_not_connected");
                }
            }
            let group_page = if c.group.is_some_and(|g| c.groups.contains_key(&g)) { Page::Group } else { Page::JoinGroup };
            let mut open = None;
            // SVC: Ctrl+Alt with the menu key starts the setup again.
            let alt = ["key.keyboard.left.alt", "key.keyboard.right.alt"].iter().any(|k| host.is_key_down(k));
            let ctrl = ["key.keyboard.left.control", "key.keyboard.right.control"].iter().any(|k| host.is_key_down(k));
            // SVC: Alt alone with the menu key shows or hides the debug overlay.
            if alt && !ctrl && host.consume_click(MOD_ID, "voice_chat") {
                while host.consume_click(MOD_ID, "voice_chat") {}
                c.debug = !c.debug;
            }
            if alt && ctrl && host.consume_click(MOD_ID, "voice_chat") {
                while host.consume_click(MOD_ID, "voice_chat") {}
                let cfg = c.config(host);
                cfg.onboarding_finished = false;
                cfg.save("onboarding_finished", false);
                overlay(host, "message.voicechat.onboarding.reset");
                changed = true;
            }
            for (id, page) in [("voice_chat", Page::Main), ("voice_chat_settings", Page::Settings), ("voice_chat_group", group_page), ("voice_chat_adjust_volumes", crate::screen::volumes_page())] {
                if !host.consume_click(MOD_ID, id) {
                    continue;
                }
                if id == "voice_chat_group" && !(c.groups_enabled && c.session.is_some()) {
                    overlay(host, "message.voicechat.groups_disabled");
                } else {
                    open = Some(page);
                }
            }
            if let Some(page) = open.filter(|_| host.mod_screen_open(MOD_ID)) {
                c.ui = Some(Ui::new(page));
            }
            let mut sends = Vec::new();
            let mut restart = false;
            let mut toggle_test = false;
            let mut finish = None;
            let mut test_speaker = false;
            let mut toggle_recording = false;
            while host.consume_click(MOD_ID, "voice_chat_toggle_recording") {
                toggle_recording = !onboarding;
            }
            if let Some(ui) = &mut c.ui {
                for p in std::mem::take(&mut ui.pending) {
                    match p {
                        Pending::Close => host.mod_screen_close(MOD_ID),
                        Pending::Bind(id, key) => {
                            host.set_keybind(MOD_ID, id, &key, 0);
                        }
                        Pending::StateChanged => changed = true,
                        Pending::Send(p) => sends.push(p),
                        Pending::RestartAudio => restart = true,
                        Pending::MicTest => toggle_test = true,
                        Pending::FinishOnboarding(open_menu) => finish = Some(open_menu),
                        Pending::TestSpeaker => test_speaker = true,
                        Pending::ToggleRecording => toggle_recording = true,
                        Pending::OpenFolder(folder) => {
                            let dir = if folder.is_empty() { host.instance_dir().join("voicechat_recordings") } else { std::path::PathBuf::from(folder) };
                            match std::fs::create_dir_all(&dir) {
                                Ok(()) => open_folder(&dir),
                                Err(e) => log::warn!(logger: crate::horizon::OWN_LOG, "Can't create {}: {e}", dir.display()),
                            }
                        }
                    }
                }
                if host.mod_screen() != Some(MOD_ID) {
                    // Closed (Escape or the menu key): the mic test ends with the screen, as in SVC.
                    if let Some(cfg) = &mut c.config {
                        ui.finish_drag(cfg);
                    }
                    c.ui = None;
                    if let Some(s) = &c.session {
                        s.shared.mic_test.store(false, Relaxed);
                    }
                    c.mic_test = None;
                }
            }
            if toggle_recording {
                c.toggle_recording(host);
            }
            c.poll_recording(host);
            if let Some(open_menu) = finish {
                // SVC's finishOnboarding: muted for voice activation, not deafened, done.
                let cfg = c.config(host);
                let voice = cfg.activation == crate::config::Activation::Voice;
                cfg.set_muted(voice);
                cfg.set_disabled(false);
                cfg.onboarding_finished = true;
                cfg.save("onboarding_finished", true);
                changed = true;
                if open_menu {
                    c.ui = Some(Ui::new(Page::Main));
                } else {
                    host.mod_screen_close(MOD_ID);
                }
            }
            // SVC's TestSoundPlayer: one at a time, through the voice speaker or a speaker of its own.
            if c.test_sound.as_ref().is_some_and(|(_, at)| at.elapsed() > std::time::Duration::from_millis(450 + 20 * 16 + 250)) {
                c.test_sound = None;
            }
            if test_speaker && c.test_sound.is_none() {
                const TEST: Uuid = crate::audio::TEST_SOUND;
                let sound = crate::audio::test_sound();
                let own = match (&c.session, &c.audio) {
                    (Some(s), Some(_)) => {
                        s.mixer.lock().unwrap_or_else(|e| e.into_inner()).play(TEST, &sound);
                        None
                    }
                    _ => c.config.as_ref().map(|cfg| {
                        let mixer: std::sync::Arc<Mutex<crate::audio::Mixer>> = Default::default();
                        mixer.lock().unwrap_or_else(|e| e.into_inner()).play(TEST, &sound);
                        Audio::start("", &cfg.speaker, None, mixer)
                    }),
                };
                c.test_sound = Some((own, std::time::Instant::now()));
            }
            if toggle_test {
                c.mic_test = if c.mic_test.is_some() { None } else { start_mic_test(c) };
            }
            if let (Some((t, _)), Some(mic)) = (&c.mic_test, c.mic_settings()) {
                *t.shared.mic.lock().unwrap_or_else(|e| e.into_inner()) = mic;
                t.shared.ptt.store(held(host, "push_to_talk"), Relaxed);
                t.shared.whisper.store(held(host, "whisper"), Relaxed);
            }
            if restart {
                c.restart_audio();
            }
            for p in &sends {
                send(host, p);
            }
            if c.session.as_ref().is_some_and(Session::timed_out) {
                log::info!(logger: crate::horizon::OWN_LOG, "Voice connection timed out; reconnecting");
                c.timed_out();
                return;
            }
            let (Some(mic), Some(cfg), Some(s)) = (c.mic_settings(), c.config.as_ref(), c.session.as_ref()) else { return };
            *s.shared.mic.lock().unwrap_or_else(|e| e.into_inner()) = mic;
            s.shared.ptt.store(held(host, "push_to_talk"), Relaxed);
            s.shared.whisper.store(held(host, "whisper"), Relaxed);
            if s.is_connected() && (changed || !c.state_sent) {
                c.state_sent = true;
                let disabled = cfg.disabled || !cfg.onboarding_finished;
                send(host, &ToServer::UpdateState { muted: cfg.muted, disabled });
                if c.legacy {
                    // SVC 2.4.x to 2.6.x's own channel: only whether we're deafened.
                    send_raw(host, LEGACY_UPDATE_STATE, &[disabled as u8]);
                }
            }
            if cfg.disabled || !cfg.onboarding_finished {
                s.mixer.lock().unwrap_or_else(|e| e.into_inner()).clear();
            } else if let Some(cam) = host.camera() {
                let near = std::cell::OnceCell::new();
                s.update_positions(cam.position, cam.yaw, cfg.voice_chat_volume as f32, cfg.audio_type != crate::config::AudioType::Off, |p| {
                    host.player(p.as_u128()).and_then(|p| p.entity().eye_position(&*host)).or_else(|| {
                        near.get_or_init(|| players_near(&*host, cam.position)).get(&c.states.get(&p)?.name).copied()
                    })
                }, |id, category| {
                    if category.is_none() && !c.states.contains_key(&id) {
                        log_once("Heard a voice that is no known player's: no talking icon for it");
                    }
                    // SVC's AudioChannel: a player's own volume, else its category's, else "other".
                    (if cfg.usernames.contains_key(&id) || c.states.contains_key(&id) {
                        cfg.player_volume(id)
                    } else if let Some(cat) = category {
                        cfg.effective_category_volume(cat, &c.categories)
                    } else {
                        cfg.category_volume("other")
                    }) as f32
                });
            }
        });
    }

    fn client_chat_received(&self, host: &mut dyn ClientHost, event: &mut ClientChatReceivedEvent<'_>) -> Flow {
        // An older SVC server said our version is incompatible, naming its own version: ask in
        // its protocol now, not in 5 s, and stay on it (see `request_secret`).
        let mod_api::text::TextContent::Translatable { key, arguments, .. } = &event.message.content else { return Flow::Continue };
        if !event.system || key != "message.voicechat.incompatible_version" {
            return Flow::Continue;
        }
        let named = arguments.first().and_then(|a| match &a.content {
            mod_api::text::TextContent::Literal(v) => protocol_of(v),
            _ => None,
        });
        with_client(|c| {
            // Unnamed: the next older protocol we speak.
            let Some(version) = named.or_else(|| PROTOCOLS.iter().copied().find(|&v| v < c.asked_version)) else { return };
            if c.server_has_voice || version == c.asked_version {
                return;
            }
            log::info!(logger: crate::horizon::OWN_LOG, "The server speaks compatibility version {version}");
            c.answered_version = Some(version);
            let n = c.last_request.map_or(0, |(_, n)| n);
            request_secret(host, c, n + 1);
        });
        Flow::Continue
    }

    fn client_disconnecting(&self, _: &dyn ClientHost, _: &mut ClientDisconnectingEvent) {
        with_client(|c| {
            c.reset();
            c.answered_version = None;
        });
    }

    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        let mouse = event.screen.mouse;
        with_ui(host, |ui, ctx| ui.draw(&mut *event.draw, host, ctx, mouse));
    }

    fn screen_mouse_button_pressed_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseButtonPressedPreEvent<'_>) -> Flow {
        let (at, button, modifiers) = (event.screen.mouse, event.button, event.modifiers);
        flow(with_ui(host, |ui, ctx| ui.press(host, ctx, at, button, modifiers)))
    }

    fn screen_mouse_dragged_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseDraggedPreEvent<'_>) -> Flow {
        let (at, button) = (event.screen.mouse, event.button);
        flow(with_ui(host, |ui, ctx| ui.dragged(host, ctx, at, button)))
    }

    fn screen_mouse_button_released_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseButtonReleasedPreEvent<'_>) -> Flow {
        let button = event.button;
        flow(with_ui(host, |ui, ctx| ui.released(ctx, button)))
    }

    fn screen_mouse_scrolled_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseScrolledPreEvent<'_>) -> Flow {
        let dy = event.scroll[1];
        flow(with_ui(host, |ui, ctx| ui.scrolled(host, ctx, dy)))
    }

    fn screen_key_pressed_pre(&self, host: &dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
        let (key, modifiers) = (event.key, event.modifiers);
        flow(with_ui(host, |ui, _| ui.key(host, key, modifiers)))
    }

    fn screen_char_typed_pre(&self, host: &dyn ClientHost, event: &mut ScreenCharTypedPreEvent<'_>) -> Flow {
        let c = event.c;
        flow(with_ui(host, |ui, _| ui.typed(host, c)))
    }

    /// SVC's `onRenderName`: the voice icon right of another player's name tag.
    fn render_player_post(&self, host: &dyn ClientHost, event: &mut RenderPlayerPostEvent<'_>) {
        // Where each drawn player is, for the quick volume wheel.
        if !event.who.local {
            if let Some(eye) = host.entity(event.player.id).and_then(|e| e.eye_position(host)) {
                with_client(|c| {
                    if c.seen_players.len() > 256 {
                        c.seen_players.retain(|_, (_, t)| t.elapsed() < std::time::Duration::from_secs(1));
                    }
                    c.seen_players.insert(event.who.name.to_owned(), (eye, std::time::Instant::now()));
                });
            }
        }
        if event.who.local || host.hud_mode() != mod_api::HudMode::AllVisible {
            return;
        }
        let Some((icon, drawn_name)) = with_client(|c| Some((nametag_icon(c, event.who.name)?, c.drawn_names.get(event.who.name).cloned()))) else { return };
        let talking = matches!(icon, "speaker" | "whisper_speaker");
        let Some(cam) = host.camera() else { return };
        // SVC draws only beside a shown name tag: vanilla's shouldShowName and the 64-block
        // name tag range. Not its rule that a ridden player has no tag: servers hang their own
        // tags on players as riders (text displays), and the icon belongs beside those too.
        // shortcut: team name tag rules and see-friendly-invisibles aren't readable on the client; add when the API has them.
        let Some(entity) = host.entity(event.player.id) else { return };
        let spectating = host.local_player().and_then(|p| p.is_spectator(host)).unwrap_or(false);
        if entity.is_invisible(host) == Some(true) && !spectating {
            return;
        }
        if entity.position(host).is_some_and(|p| (0..3).map(|i| (p[i] - cam.position[i]).powi(2)).sum::<f64>() > 64.0 * 64.0) {
            return;
        }
        // The name tag sits half a block over the entity's current height (crouching, swimming,
        // scale and babies included).
        let height = entity.dimensions(host).map_or(1.8, |d| d[1]) as f32 + 0.5;
        let plain = event.draw.text_width(&mod_api::Text::literal(event.who.name)).unwrap_or(6.0 * event.who.name.len() as f32);
        let width = tag_width(plain, drawn_name.and_then(|n| event.draw.text_width(&n).ok()));
        let quad = nametag_quad(event.player.body_yaw, cam.yaw, cam.pitch, (width / 2.0).floor() + 2.0, height);
        let drawn = event.draw.quad(&crate::screen::icon_path("entity/nametag", icon), quad, [0.0, 0.0, 16.0, 16.0], 0xFFFFFF);
        if talking {
            log_once(match (drawn, entity.is_vehicle(host) == Some(true)) {
                (true, false) => "Talking icon drawn by a name tag",
                (true, true) => "Talking icon drawn by a server's own name tag",
                (false, _) => "Talking icon not drawn: no texture",
            });
        }
    }

    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        let draw = &mut *event.draw;
        // The quick volume wheel's popup, over the hotbar: while its key is held, and a moment
        // after a change.
        let recent = with_client(|c| c.quick_volume_changed.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500)));
        if !recent && !held(host, QUICK_VOLUME) {
            // Let go and the popup gone: the next hold looks for a player again.
            with_client(|c| (c.quick_volume_lock, c.quick_volume_was_held) = (None, false));
        }
        if (recent || held(host, QUICK_VOLUME)) && host.hud_mode() == mod_api::HudMode::AllVisible && host.current_screen().is_none() {
            // Only over a player: Alt is also held for Alt+Tab and the debug overlay.
            let target = with_client(|c| {
                let (id, name) = quick_volume_target(host, c)?;
                Some((id, name, c.config(host).player_volume(id)))
            });
            if let Some((id, name, volume)) = target {
                let hint = crate::screen::tr(host, "message.voicechat.quick_volume.hint", &[]);
                crate::screen::draw_quick_volume(draw, id, &name, &hint, volume);
            }
        }
        if let Some(lines) = with_client(|c| c.debug.then(|| debug_lines(host, c))) {
            // SVC's DebugOverlay.drawRight: right-aligned from y 25, a 1 px grey backing per line.
            let w = draw.size()[0];
            for (i, line) in lines.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
                let tw = draw.text_width(line);
                let (x, y) = (w - tw - 5.0, 25.0 + i as f32 * 10.0);
                draw.fill([x - 1.0, y - 1.0, tw + 1.0, 10.0], 0x9050_5050);
                draw.text(line, [x, y], 0xFFFF_FFFF, false);
            }
        }
        let Some((name, pos, scale)) = with_client(|c| {
            let cfg = c.config.as_ref()?;
            if cfg.hide_icons || !cfg.show_hud_icons {
                return None;
            }
            if cfg.show_group_hud {
                let Client { config: Some(cfg), session, groups, states, group, own, groups_enabled, categories, .. } = c else { return None };
                let ctx = Ctx { cfg, session: session.as_ref(), groups, states, group: *group, own: *own, groups_enabled: *groups_enabled, categories, test: None, can_enable: true };
                crate::screen::draw_group_hud(draw, &ctx);
            }
            let cfg = c.config.as_ref()?;
            Some((icon(c)?, cfg.hud_icon_pos.map(|p| p as f32), cfg.hud_icon_scale as f32))
        }) else {
            return;
        };
        // SVC's renderIcon: a negative position counts from the right or bottom, and the icon
        // then sits on the other side of it; the scale grows it from that corner.
        let [w, h] = draw.size();
        let [x, y] = [if pos[0] < 0.0 { w + pos[0] } else { pos[0] }, if pos[1] < 0.0 { h + pos[1] } else { pos[1] }];
        let size = 16.0 * scale;
        let dst = [if pos[0] < 0.0 { x - size } else { x }, if pos[1] < 0.0 { y - size } else { y }, size, size];
        if !draw.sprite(&crate::screen::icon_path("gui/sprites/hud", name), [0.0, 0.0, 16.0, 16.0], dst, None) {
            // No texture (resources not loaded yet): a plain marker in the same place.
            let colour = if name == "microphone" || name == "whisper" { 0xFF4CAF50 } else { 0xFFE53935 };
            draw.fill(dst, colour);
        }
    }
}

/// SVC's DebugOverlay text; an empty line is a gap.
fn debug_lines(host: &dyn ClientHost, c: &Client) -> Vec<String> {
    let key = host.mod_key(MOD_ID, "voice_chat").map_or_else(|| "key.keyboard.unknown".to_owned(), |k| k.0);
    let key = crate::screen::key_name(host, &key);
    let mut out = vec![format!("Simple Voice Chat {} debug overlay", env!("CARGO_PKG_VERSION")), format!("Press ALT + {key} to toggle"), String::new()];
    let Some(session) = &c.session else {
        out.push("Voice chat not running".into());
        return out;
    };
    out.push(format!("UUID: {}", c.own.map_or_else(|| "N/A".into(), |u| u.to_string())));
    out.push(String::new());
    out.push(format!("Groups: {}", c.groups.len()));
    out.push(match c.group.and_then(|g| c.groups.get(&g)) {
        Some(g) => format!("Group: {} Name: {} Password: {} Persistent: {} Type: {}", &g.id.to_string()[24..], g.name, g.has_password, g.persistent, format!("{:?}", g.kind).to_uppercase()),
        None => "Group: N/A".into(),
    });
    let cfg = c.config.as_ref();
    out.push(format!(
        "States: {} Disconnected: {} Disabled: {} Muted: {}",
        c.states.len(),
        !session.is_connected(),
        cfg.is_some_and(|c| c.disabled),
        cfg.is_some_and(|c| c.muted)
    ));
    out.push(String::new());
    let channels = session.channel_debug();
    out.push(format!("Audio Channels: {}", channels.len()));
    for (id, held) in channels.iter().take(4) {
        out.push(format!("ID: {} Reordering: {held}", &id.to_string()[24..]));
    }
    if channels.len() > 4 {
        out.push(format!("{} more channels", channels.len() - 4));
    }
    out
}

fn flow(handled: Option<bool>) -> Flow {
    if handled == Some(true) { Flow::Cancel } else { Flow::Continue }
}

/// Logs `what` the first time only.
fn log_once(what: &'static str) {
    static SEEN: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&what) {
        seen.push(what);
        log::info!(logger: crate::horizon::OWN_LOG, "{what}");
    }
}

/// A name tag's width: the name as the server decorates it, when wider than the plain one. A
/// player list line can carry more than the tag does, so at most 80 pixels wider.
fn tag_width(plain: f32, drawn: Option<f32>) -> f32 {
    drawn.unwrap_or(plain).clamp(plain, plain + 80.0)
}

/// Which icon SVC puts by a player's name, in its order; None for none.
fn nametag_icon(c: &Client, name: &str) -> Option<&'static str> {
    let cfg = c.config.as_ref()?;
    if cfg.hide_icons || !cfg.show_nametag_icons || !cfg.onboarding_finished || c.joined_at.is_none() {
        return None;
    }
    let Some(s) = c.states.values().find(|s| s.name == name) else {
        // A player the server never told us about: a fake player (a bot).
        return cfg.show_fake_players_disconnected.then_some("disconnected");
    };
    let session = c.session.as_ref();
    let own_group = c.own.and_then(|id| c.states.get(&id)).and_then(|o| o.group);
    Some(if session.is_some_and(|v| v.is_whispering(s.uuid)) {
        "whisper_speaker"
    } else if session.is_some_and(|v| v.is_speaking(s.uuid)) {
        "speaker"
    } else if s.disconnected {
        "disconnected"
    } else if s.group.is_some() && s.group != own_group {
        "group"
    } else if s.force_disabled {
        "speaker_forced_off"
    } else if s.disabled {
        "speaker_off"
    } else if s.force_muted {
        "microphone_forced_off"
    } else if s.muted {
        "microphone_off"
    } else {
        return None;
    })
}

/// The icon's corners in the player's render frame (feet, +z the way the body faces, +x its
/// left, +y up): 10 name-tag pixels square, `offset` pixels right of the name's centre, as SVC
/// places it 0.5 above the name tag's attachment (a standing player's 1.8), facing the camera.
fn nametag_quad(body_yaw: f32, cam_yaw: f32, cam_pitch: f32, offset: f32, height: f32) -> [[f32; 3]; 4] {
    const PX: f32 = 0.025;
    let (by, cy, cp) = (body_yaw.to_radians(), cam_yaw.to_radians(), cam_pitch.to_radians());
    let right = [-cy.cos(), 0.0, -cy.sin()];
    let fwd = [-cy.sin() * cp.cos(), -cp.sin(), cy.cos() * cp.cos()];
    let up = [right[1] * fwd[2] - right[2] * fwd[1], right[2] * fwd[0] - right[0] * fwd[2], right[0] * fwd[1] - right[1] * fwd[0]];
    // World axes into the body's: x along its left, z along its facing.
    let body = |v: [f32; 3]| [v[0] * by.cos() + v[2] * by.sin(), v[1], -v[0] * by.sin() + v[2] * by.cos()];
    let at = |x: f32, y: f32| {
        let w = [0, 1, 2].map(|i| (right[i] * x - up[i] * y) * PX);
        let b = body(w);
        [b[0], b[1] + height, b[2]]
    };
    let (x0, x1, y0, y1) = (offset, offset + 10.0, 0.25, 10.25);
    [at(x0, y0), at(x0, y1), at(x1, y1), at(x1, y0)]
}

#[cfg(test)]
mod nametag_tests {
    #[test]
    fn the_icon_clears_a_rank_in_the_name() {
        let w = super::tag_width;
        assert_eq!((w(40.0, None), w(40.0, Some(70.0)), w(40.0, Some(20.0)), w(40.0, Some(500.0))), (40.0, 70.0, 40.0, 120.0));
    }

    #[test]
    fn icon_faces_the_camera_right_of_the_name() {
        // Camera and body both facing south (+z): screen right is world -x, which is the body's -x.
        let q = super::nametag_quad(0.0, 0.0, 0.0, 10.0, 2.3);
        assert!((q[0][0] + 0.25).abs() < 1e-5 && q[2][0] < q[0][0]);
        assert!(q[0][1] > q[1][1] && (q[0][1] - 2.29375).abs() < 1e-4);
        // Body turned to face west (90): world -x is the body's forward, +z.
        let q = super::nametag_quad(90.0, 0.0, 0.0, 10.0, 2.3);
        assert!((q[0][2] - 0.25).abs() < 1e-5 && q[0][0].abs() < 1e-5);
    }
}

#[cfg(test)]
mod quick_volume_tests {
    use super::*;

    #[test]
    fn picks_the_player_in_the_crosshair() {
        let eye = [0.0, 65.62, 0.0];
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        // Facing +Z (yaw 0, level): `a` straight ahead 10 blocks off, `b` well to the side.
        let players = [(a, [0.0, 65.62, 10.0]), (b, [5.0, 65.62, 10.0])];
        assert_eq!(aimed_at(eye, 0.0, 0.0, players), Some(a));
        // Aiming at a's chest still counts; aiming far left or behind finds nobody.
        assert_eq!(aimed_at(eye, 0.0, 4.0, [(a, [0.0, 65.62, 10.0])]), Some(a));
        assert_eq!(aimed_at(eye, 90.0, 0.0, players), None);
        assert_eq!(aimed_at(eye, 180.0, 0.0, players), None);
        // Yaw 90 faces -X.
        assert_eq!(aimed_at(eye, 90.0, 0.0, [(b, [-8.0, 65.62, 0.0])]), Some(b));
    }
}

#[cfg(test)]
mod protocol_tests {
    #[test]
    fn names_the_protocol_of_an_svc_version() {
        let p = super::protocol_of;
        assert_eq!((p("2.6.x"), p("2.5.30"), p("1.20.4-2.4.32"), p("1.21.11-2.7.0")), (Some(20), Some(18), Some(17), Some(21)));
        assert_eq!((p("2.3.1"), p("weird")), (None, None));
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;

    #[test]
    fn the_group_survives_a_voice_timeout() {
        let (me, group) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut c = Client::default();
        c.set_own(me);
        c.set_group(Some(group));
        // SVC 2.6.x sends no state of ours: the group we remember stays, with us in it.
        c.timed_out();
        c.set_own(me);
        assert_eq!((c.group, c.states[&me].group), (Some(group), Some(group)));
        // Otherwise the server's word counts: moved to another group, or out of it, meanwhile.
        for now in [Some(Uuid::from_u128(3)), None] {
            c.timed_out();
            c.states.insert(me, PlayerState { group: now, ..PlayerState::default_disconnected(me, "me") });
            c.set_own(me);
            assert_eq!(c.group, now);
        }
        // A real leave forgets it.
        c.set_group(Some(group));
        c.reset();
        assert_eq!(c.group, None);
    }

    #[test]
    fn we_have_our_name_alone_in_a_group() {
        let me = Uuid::from_u128(1);
        let mut c = Client::default();
        c.set_own(me);
        c.set_group(Some(Uuid::from_u128(2)));
        c.name_own(|| None);
        assert_eq!(c.states[&me].name, "", "not known yet: tried again next tick");
        c.name_own(|| Some("me".into()));
        c.name_own(|| Some("other".into()));
        assert_eq!(c.states[&me].name, "me");
    }

    #[test]
    fn a_new_microphone_reaches_a_running_mic_test() {
        let dir = std::env::temp_dir().join(format!("vc-mictest-{}", std::process::id()));
        let mut c = Client { config: Some(ClientConfig::load(&dir.join("c.properties"))), ..Default::default() };
        c.restart_audio();
        assert!(c.mic_test.is_none(), "no test running: none starts");
        c.mic_test = start_mic_test(&mut c);
        let old = c.mic_test.as_ref().unwrap().0.shared.clone();
        c.restart_audio();
        assert!(old.closed.load(Relaxed), "the test on the old microphone ends");
        assert!(c.mic_test.is_some(), "and goes on with the new one");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dropped_connection_saves_the_recording_and_does_not_mute() {
        let dir = std::env::temp_dir().join(format!("vc-drop-{}", std::process::id()));
        let mut cfg = ClientConfig::load(&dir.join("c.properties"));
        (cfg.mute_on_join, cfg.muted) = (true, false);
        let mut c = Client { config: Some(cfg), ..Default::default() };
        let muted = |c: &mut Client| {
            c.config.as_mut().unwrap().muted = false;
            c.mute_on_join();
            c.config.as_ref().unwrap().muted
        };
        assert!(muted(&mut c), "joining mutes");
        c.timed_out();
        assert!(!muted(&mut c), "reconnecting doesn't");
        assert!(muted(&mut c), "the next join does");
        c.timed_out();
        c.reset();
        assert!(muted(&mut c), "so does leaving while it was down");

        let init = InitData { secret: [7; 16], connection_id: Uuid::nil(), server_port: 0, player_uuid: Uuid::nil(), codec: crate::proto::Codec::Voip, mtu_size: 1275, voice_chat_distance: 48.0, keep_alive: 1000, groups_enabled: true, voice_host: String::new(), allow_recording: true, legacy: false, cbc: false, no_channel_ids: false };
        let s = Session::connect(init, "127.0.0.1:9".parse().unwrap(), c.mic_settings().unwrap()).unwrap();
        let r = crate::record::Recorder::start(&dir, "", 9).unwrap();
        r.mono(Uuid::nil(), &[0.1; 960]);
        let folder = r.dir.clone();
        *s.shared.recorder.lock().unwrap() = Some(r);
        c.session = Some(s);
        c.timed_out();
        let (saved, done) = c.saving.take().expect("saving");
        assert_eq!((saved, done.recv().unwrap()), (folder.clone(), Ok(())));
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
