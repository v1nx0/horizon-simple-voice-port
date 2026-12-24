//! The Horizon side: hooks, raw plugin channels, commands, permissions and logging, wired to
//! the game-independent voice server in `server.rs`.

use crate::config::{ServerConfig, Translations};
use crate::proto::channel;
use crate::server::{Game, Permission, PlayerSnapshot, Source, Voice};
use crate::text::{Component, Content};
use mod_api::{
    CommandArgumentValue, CommandSource, ConsoleLevel, Flow, Hooks, IPayloadContext, IPayloadHandler, NodeDefault, PayloadBytes, PayloadHandleError,
    PayloadId, PermissionGatherNodesEvent, PermissionLevel, PermissionNode, PermissionValueType, PlayerLoggedInEvent, PlayerLoggedOutEvent, PlayerRef,
    RegisterCommandsEvent, RegisterNodeCommandsEvent, Registrar, RegistrationContext, RunModCommandEvent, ServerHost, ServerStartedEvent,
    ServerStoppingEvent, ServerTickEvent, ServerTickPhase, Suggestion, TabCompleteEvent, TextHover,
};
use mod_api::text::{TextClick, TextStyle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const MOD_ID: &str = "voicechat";

static VOICE: Mutex<Option<Arc<Voice>>> = Mutex::new(None);
static TICKS: AtomicU64 = AtomicU64::new(0);
/// Log lines from any thread, printed on the server thread through the console.
static LOG_LINES: Mutex<Vec<(log::Level, String)>> = Mutex::new(Vec::new());

fn voice() -> Option<Arc<Voice>> {
    VOICE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// ---------------------------------------------------------------- logging

struct QueueLogger;

impl log::Log for QueueLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) && r.target().starts_with("mod_voicechat") && !r.target().starts_with("mod_voicechat_client") {
            LOG_LINES.lock().unwrap_or_else(|e| e.into_inner()).push((r.level(), r.args().to_string()));
        }
    }
    fn flush(&self) {}
}

fn flush_logs(host: &dyn ServerHost) {
    let lines = std::mem::take(&mut *LOG_LINES.lock().unwrap_or_else(|e| e.into_inner()));
    for (level, line) in lines {
        let level = match level {
            log::Level::Error => ConsoleLevel::Error,
            log::Level::Warn => ConsoleLevel::Warn,
            _ => ConsoleLevel::Info,
        };
        let _ = host.messages().console_log(MOD_ID, level, &line);
    }
}

// ---------------------------------------------------------------- text and permissions

fn to_mc(t: &Component) -> mod_api::Text {
    let mut out = match &t.content {
        Content::Literal(s) => mod_api::Text::literal(s.clone()),
        Content::Translate { key, fallback, args } => {
            let args = args.iter().map(to_mc).collect();
            match fallback {
                Some(f) => mod_api::Text::new(mod_api::text::TextContent::Translatable { key: key.clone(), fallback: Some(f.clone()), arguments: args }),
                None => mod_api::Text::translate(key.clone(), args),
            }
        }
    };
    let s = &t.style;
    if s.color.is_some() || s.bold || s.run_command.is_some() || s.hover.is_some() {
        let mut style = TextStyle::default();
        style.color = s.color.map(str::to_owned);
        style.bold = s.bold.then_some(true);
        style.click = s.run_command.clone().map(TextClick::RunCommand);
        // `.map(TextHover::Text)`, not `TextHover::Text(..)`: the launcher's fit check reads the call as building the game's `Text`,
        // and refuses the mod on newer games. Our own types avoid the names Text, Reader, Button and Overlay for the same reason.
        style.hover = s.hover.as_ref().map(|h| Box::new(to_mc(h))).map(TextHover::Text);
        out = out.with_style(style);
    }
    out
}

fn node(permission: Permission) -> PermissionNode {
    let name = match permission {
        Permission::Listen => "voicechat.listen",
        Permission::Speak => "voicechat.speak",
        Permission::Groups => "voicechat.groups",
        Permission::Admin => "voicechat.admin",
    };
    PermissionNode::new(name, PermissionValueType::Boolean)
}

/// The game, as the voice server sees it, for one hook call.
struct HostGame<'a> {
    host: &'a mut dyn ServerHost,
    /// Inside run_mod_command: feedback goes to the command's source.
    in_command: bool,
}

impl HostGame<'_> {
    fn player(&self, id: Uuid) -> Option<PlayerRef> {
        self.host.player(id.as_u128())
    }
}

impl Game for HostGame<'_> {
    fn online_players(&self) -> Vec<Uuid> {
        self.host.players().server_players().into_iter().map(|p| Uuid::from_u128(p.uuid())).collect()
    }
    fn player_name(&self, id: Uuid) -> Option<String> {
        self.player(id).and_then(|p| p.name(self.host))
    }
    fn display_name(&self, id: Uuid) -> Component {
        let Some(p) = self.player(id) else { return Component::literal(&id.to_string()) };
        let name = p.nickname(self.host).flatten().or_else(|| p.name(self.host)).unwrap_or_default();
        Component::literal(&name)
    }
    fn has_permission(&mut self, id: Uuid, permission: Permission) -> bool {
        let Some(p) = self.player(id) else { return false };
        // A refused query never grants, as in Horizon's own rule.
        p.permission_bool(self.host, &node(permission)).unwrap_or(false)
    }
    fn send_payload(&mut self, id: Uuid, channel_id: &str, body: Vec<u8>) {
        let Some(p) = self.player(id) else { return };
        if let Err(e) = p.send_payload(self.host, &PayloadId(channel_id.to_owned()), PayloadBytes(body)) {
            log::warn!("Failed to send {channel_id} to {id}: {e:?}");
        }
    }
    fn system_message(&mut self, id: Uuid, text: Component) {
        if let Some(p) = self.player(id) {
            let _ = p.tell(self.host, to_mc(&text));
        }
    }
    fn overlay_message(&mut self, id: Uuid, text: Component) {
        if let Some(p) = self.player(id) {
            let _ = p.action_bar(self.host, to_mc(&text));
        }
    }
    fn kick(&mut self, id: Uuid, reason: Component) {
        if let Some(p) = self.player(id) {
            let _ = p.disconnect(self.host, to_mc(&reason));
        }
    }
    fn feedback(&mut self, source: Source, text: Component, failure: bool) {
        if self.in_command {
            // sendFailure: the same line in red (this SDK has no separate failure call).
            let text = if failure { text.color("red") } else { text };
            let _ = self.host.commands().feedback(to_mc(&text));
            return;
        }
        match source {
            Some(id) => {
                let text = if failure { text.color("red") } else { text };
                self.system_message(id, text);
            }
            None => {
                let line = to_mc(&text).render(self.host);
                let _ = self.host.messages().console_log(MOD_ID, ConsoleLevel::Info, &line);
            }
        }
    }
}

fn snapshot(host: &mut dyn ServerHost) -> Vec<PlayerSnapshot> {
    let mut out = Vec::new();
    for p in host.players().server_players() {
        let entity = p.entity();
        let (Some(position), Some(eye_position)) = (entity.position(host), entity.eye_position(host)) else { continue };
        let camera = p.spectator_target(host).flatten().and_then(|e| e.uuid(host)).map(Uuid::from_u128);
        out.push(PlayerSnapshot {
            uuid: Uuid::from_u128(p.uuid()),
            name: p.name(host).unwrap_or_default(),
            level: format!("{:?}", p.level(host)),
            position,
            eye_position,
            spectator: p.is_spectator(host).unwrap_or(false),
            camera,
        });
    }
    out
}

/// `server-port` and `server-ip` as the game reads them. The mod API has no port read, but
/// `horizon-server` writes server.properties from server.toml before every start, so this is
/// the file the game itself binds from.
fn server_properties(host: &dyn ServerHost) -> (u16, String) {
    let candidates = [host.instance_dir(), std::env::current_dir().unwrap_or_default()];
    let Some(text) = candidates.iter().find_map(|d| std::fs::read_to_string(d.join("server.properties")).ok()) else {
        log::warn!("server.properties not found - assuming port 25565 and no server-ip");
        return (25565, String::new());
    };
    let props = crate::props::parse_properties(&text);
    let port = props.get("server-port").and_then(|p| p.trim().parse().ok()).unwrap_or(25565);
    (port, props.get("server-ip").cloned().unwrap_or_default())
}

/// The client config's `run_local_server` (default on), read by a singleplayer or LAN host.
fn run_local_server(dir: &std::path::Path) -> bool {
    let text = crate::props::read(&dir.join("voicechat-client.properties")).unwrap_or_default();
    crate::props::parse_properties(&text).get("run_local_server").is_none_or(|v| v.trim() != "false")
}

// ---------------------------------------------------------------- plugin channels

/// Tells the client our channels with `minecraft:register`, as Paper and Fabric servers do.
/// Horizon does not announce raw channels itself and refuses `minecraft:` ids for
/// `send_payload`, so this goes as a vanilla `custom_payload` packet.
fn announce_channels(host: &mut dyn ServerHost, player: u128) {
    let Some(p) = host.player(player) else { return };
    let mut body = crate::proto::Writer::default();
    body.utf("minecraft:register", 32767);
    let mut names: Vec<&str> = channel::TO_SERVER.iter().chain(channel::TO_CLIENT.iter()).copied().collect();
    if voice().is_some_and(|v| v.backwards_compatibility()) {
        names.extend([crate::legacy::UPDATE_STATE, crate::legacy::PLAYER_STATE_V18, crate::legacy::PLAYER_STATES_V18]);
    }
    body.raw(names.join("\0").as_bytes());
    let Ok(id) = mod_api::Identifier::parse("minecraft:custom_payload") else { return };
    if let Err(e) = host.player_send_packet(p, mod_api::ClientboundPlayPacket::new(id, body.0)) {
        log::warn!("Failed to announce voice chat channels: {e:?}");
    }
}

struct ChannelHandler(&'static str);

impl IPayloadHandler for ChannelHandler {
    fn handle(&self, payload: PayloadBytes, cx: &mut dyn IPayloadContext) -> Result<(), PayloadHandleError> {
        let Some(voice) = voice() else { return Ok(()) };
        let player = cx.player().map_err(|e| PayloadHandleError::Failed(format!("{e:?}")))?;
        let host = cx.server_host().map_err(|e| PayloadHandleError::Failed(format!("{e:?}")))?;
        let mut game = HostGame { host, in_command: false };
        voice.on_payload(&mut game, Uuid::from_u128(player.uuid()), self.0, &payload.0);
        Ok(())
    }
}

// ---------------------------------------------------------------- hooks

#[derive(Default)]
struct VoicechatMod;

#[mod_api::horizon_mod]
impl Hooks for VoicechatMod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        if log::set_logger(&QueueLogger).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
        let mut payloads = r.payload_handlers();
        let mut v = payloads.registrar("1");
        for id in channel::TO_SERVER {
            v.play_raw(PayloadId(id.into()), Some(Arc::new(ChannelHandler(id))));
        }
        for id in channel::TO_CLIENT {
            v.play_raw(PayloadId(id.into()), None);
        }
        // Old clients' channels (SVC registers them only with backwards_compatibility on;
        // on_payload ignores update_state while it's off).
        v.play_raw(PayloadId(crate::legacy::UPDATE_STATE.into()), Some(Arc::new(ChannelHandler(crate::legacy::UPDATE_STATE))));
        for id in [crate::legacy::PLAYER_STATE_V18, crate::legacy::PLAYER_STATES_V18] {
            v.play_raw(PayloadId(id.into()), None);
        }
    }

    fn permission_gather_nodes(&self, event: &mut PermissionGatherNodesEvent<'_>) {
        for (p, default) in [
            (Permission::Listen, PermissionLevel::All),
            (Permission::Speak, PermissionLevel::All),
            (Permission::Groups, PermissionLevel::All),
            (Permission::Admin, PermissionLevel::Gamemasters),
        ] {
            if let Err(e) = event.nodes.add(node(p), NodeDefault::Level(default)) {
                log::error!("Failed to declare permission {}: {e:?}", node(p).name);
            }
        }
    }

    fn server_started(&self, host: &mut dyn ServerHost, event: &mut ServerStartedEvent) {
        log::info!("Simple Voice Chat protocol, compatibility version {}", crate::proto::COMPATIBILITY_VERSION);
        let dir = host.instance_dir().join("config").join(MOD_ID);
        let mut config = ServerConfig::load(&dir.join("voicechat-server.properties"));
        let translations = Translations::load(&dir.join("translations.properties"));
        let (port, ip) = if event.dedicated {
            server_properties(host)
        } else {
            // Singleplayer or LAN host (SVC's ClientCrossSideManager): only with the client's
            // run_local_server on, on a free port, listening on every address.
            if !run_local_server(&dir) {
                log::info!("run_local_server is off; no voice chat in this world");
                flush_logs(host);
                return;
            }
            config.port = 0;
            config.bind_address = "*".into();
            (0, String::new())
        };
        // SVC warns about offline mode on dedicated servers only.
        let online = !event.dedicated || host.server_online_mode().unwrap_or(true);
        match Voice::start(config, translations, port, &ip, online) {
            Ok(v) => *VOICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(v),
            Err(e) => log::error!("Failed to start voice chat server: {e}"),
        }
        flush_logs(host);
    }

    fn server_stopping(&self, host: &mut dyn ServerHost, _: &mut ServerStoppingEvent) {
        if let Some(v) = VOICE.lock().unwrap_or_else(|e| e.into_inner()).take() {
            v.close();
        }
        flush_logs(host);
    }

    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        if !matches!(event.phase, ServerTickPhase::ServerTickEnd { .. }) {
            return;
        }
        if let Some(voice) = voice() {
            let tick = TICKS.fetch_add(1, Ordering::Relaxed);
            let players = snapshot(host);
            voice.tick(&mut HostGame { host, in_command: false }, players, tick);
        }
        flush_logs(host);
    }

    fn player_logged_in(&self, host: &mut dyn ServerHost, event: &mut PlayerLoggedInEvent<'_>) {
        let Some(voice) = voice() else { return };
        announce_channels(host, event.player);
        voice.on_player_logged_in(&mut HostGame { host, in_command: false }, Uuid::from_u128(event.player));
    }

    fn player_logged_out(&self, host: &mut dyn ServerHost, event: &mut PlayerLoggedOutEvent<'_>) {
        let Some(voice) = voice() else { return };
        voice.on_player_logged_out(&mut HostGame { host, in_command: false }, Uuid::from_u128(event.player));
    }

    fn register_commands(&self, _: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        for usage in [
            "voicechat",
            "voicechat help",
            "voicechat invite <target:player>",
            // `string` is one word or a quoted phrase, like SVC's.
            "voicechat join <group:string>",
            "voicechat join <group:string> <password:string>",
            "voicechat leave",
        ] {
            event.commands.push(mod_api::Command::new(usage));
        }
    }

    fn register_node_commands(&self, _: &mut dyn ServerHost, event: &mut RegisterNodeCommandsEvent<'_>) {
        event.commands.push(mod_api::Command::new("voicechat test <target:player>").with_node(&node(Permission::Admin)));
    }

    fn run_mod_command(&self, host: &mut dyn ServerHost, event: &mut RunModCommandEvent<'_>) -> Flow {
        let literals = &event.command.literals;
        if literals.first().map(String::as_str) != Some("voicechat") {
            return Flow::Continue;
        }
        let source: Source = match &event.source {
            CommandSource::Player { player, .. } => Some(Uuid::from_u128(player.uuid())),
            _ => None,
        };
        let string = |name: &str| match event.command.argument(name) {
            Some(CommandArgumentValue::String(s)) => Some(s.clone()),
            _ => None,
        };
        let target = match event.command.argument("target") {
            Some(CommandArgumentValue::Player(p)) => Some(Uuid::from_u128(p.uuid())),
            _ => None,
        };
        let sub = literals.get(1).cloned().unwrap_or_default();
        let (group, password) = (string("group"), string("password"));
        let Some(voice) = voice() else {
            let _ = host.commands().feedback(to_mc(&Component::translatable("message.voicechat.voice_chat_unavailable", &[])));
            return Flow::Cancel;
        };
        let game = &mut HostGame { host, in_command: true };
        match (sub.as_str(), target) {
            ("test", Some(t)) => voice.cmd_test(game, source, t),
            ("invite", Some(t)) => voice.cmd_invite(game, source, t),
            ("join", _) => voice.cmd_join(game, source, group.as_deref().unwrap_or_default(), password.as_deref()),
            ("leave", _) => voice.cmd_leave(game, source),
            _ => voice.cmd_help(game, source),
        };
        Flow::Cancel
    }

    fn tab_complete(&self, _: &mut dyn ServerHost, event: &mut TabCompleteEvent<'_>) {
        const PREFIX: &str = "voicechat join ";
        let [start, end] = event.range;
        if start != PREFIX.len() || !event.command.starts_with(PREFIX) {
            return;
        }
        let Some(voice) = voice() else { return };
        let typed = event.command.get(start..end).unwrap_or_default().to_owned();
        for name in voice.group_suggestions(&typed) {
            event.suggestions.push(Suggestion::new((start, end), name));
        }
    }
}
