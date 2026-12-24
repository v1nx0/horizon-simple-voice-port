//! The voice chat server: SVC's Server, ServerVoiceEvents, PlayerStateManager,
//! ServerGroupManager, PingManager and VoicechatCommands, independent of Horizon.
//!
//! Threads: a socket thread reads datagrams into a bounded queue; the process thread
//! authenticates, routes audio and sends keep-alives; everything that touches the game runs
//! on the main thread through [`Game`] (hooks, commands, and [`Voice::tick`], which drains
//! the work the process thread hands back).

use crate::config::{format_s, ServerConfig, Translations};
use crate::proto::*;
use crate::legacy;
use crate::secret::{nonce_eq, random_uuid, random_v4, NonceKey, Secret};
use crate::text::{escape_if_required, Component};
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_UDP_PACKETS_PER_SECOND: i32 = 100;
const PING_V1: Uuid = Uuid::from_u128(0x58bc9ae9_c7a8_45e4_a11c_efbb67199425);
const PING_PAYLOAD_SIZE: usize = 24;
/// After this many wrong group passwords, a player's next ones count as wrong until the window ends.
const MAX_WRONG_PASSWORDS: u32 = 5;
const WRONG_PASSWORD_WINDOW: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// voicechat.listen, everyone by default
    Listen,
    /// voicechat.speak, everyone by default
    Speak,
    /// voicechat.groups, everyone by default
    Groups,
    /// voicechat.admin, operators by default
    Admin,
}

/// Where command feedback goes: a player, or the console.
pub type Source = Option<Uuid>;

/// A player as the voice server sees them, refreshed every tick.
#[derive(Clone, Debug)]
pub struct PlayerSnapshot {
    pub uuid: Uuid,
    pub name: String,
    /// Equal for players in the same level (the dimension id).
    pub level: String,
    pub position: [f64; 3],
    pub eye_position: [f64; 3],
    pub spectator: bool,
    /// The player a spectator is looking through, if any.
    pub camera: Option<Uuid>,
}

/// What the voice server needs from the game. Called on the main thread only.
pub trait Game {
    fn online_players(&self) -> Vec<Uuid>;
    fn player_name(&self, player: Uuid) -> Option<String>;
    fn display_name(&self, player: Uuid) -> Component;
    fn has_permission(&mut self, player: Uuid, permission: Permission) -> bool;
    fn send_payload(&mut self, player: Uuid, channel: &str, body: Vec<u8>);
    fn system_message(&mut self, player: Uuid, text: Component);
    fn overlay_message(&mut self, player: Uuid, text: Component);
    fn kick(&mut self, player: Uuid, reason: Component);
    /// Command feedback: success, or failure (red).
    fn feedback(&mut self, source: Source, text: Component, failure: bool);
}

/// Token bucket of PacketRateLimiter: `per_second * 5` packets in a 5 second window.
#[derive(Default)]
struct RateLimiters {
    limit: i32,
    buckets: HashMap<Uuid, (u64, Instant)>,
}

impl RateLimiters {
    fn new(limit: i32) -> Self {
        Self { limit, buckets: HashMap::new() }
    }
    fn allow(&mut self, player: Uuid) -> bool {
        if self.limit <= 0 {
            return true;
        }
        let threshold = self.limit as u64 * 5;
        let per_token = Duration::from_nanos(5_000_000_000 / threshold);
        let now = Instant::now();
        let (amount, last) = self.buckets.entry(player).or_insert((0, now));
        let leaked = (now - *last).as_nanos() / per_token.as_nanos();
        if leaked > 0 {
            *amount = amount.saturating_sub(leaked as u64);
            *last += per_token * leaked as u32;
        }
        if *amount >= threshold {
            return false;
        }
        *amount += 1;
        true
    }
    fn remove(&mut self, player: &Uuid) {
        self.buckets.remove(player);
    }
}

struct ConnectionSecret {
    player: Uuid,
    secret: Secret,
    authenticated: bool,
    /// The client's compatibility version: older ones get their packets translated.
    version: i32,
}

struct ClientConnection {
    connection_id: Uuid,
    address: SocketAddr,
    last_keep_alive_response: Instant,
}

#[derive(Clone)]
pub struct Group {
    pub id: Uuid,
    pub name: String,
    pub password: Option<String>,
    pub persistent: bool,
    pub hidden: bool,
    pub kind: GroupType,
}

impl Group {
    fn to_client(&self) -> ClientGroup {
        ClientGroup { id: self.id, name: self.name.clone(), has_password: self.password.is_some(), persistent: self.persistent, hidden: self.hidden, kind: self.kind }
    }
}

struct Ping {
    source: Source,
    player: Uuid,
    sent: Instant,
    timestamp: i64,
    attempt: u32,
}

/// Work the process thread hands to the main thread.
enum Task {
    Kick(Uuid),
    Reconnect(Uuid),
    VoiceConnected(Uuid),
    VoiceDisconnected(Uuid),
    Feedback(Source, Component),
    ActionBar(Uuid, &'static str),
}

#[derive(Default)]
struct Core {
    /// Connection id to secret.
    secrets: HashMap<Uuid, ConnectionSecret>,
    /// Player to connection id.
    secret_of: HashMap<Uuid, Uuid>,
    connections: HashMap<Uuid, ClientConnection>,
    states: HashMap<Uuid, PlayerState>,
    groups: HashMap<Uuid, Group>,
    players: HashMap<Uuid, PlayerSnapshot>,
    compatibility: HashMap<Uuid, i32>,
    udp_limit: RateLimiters,
    tcp_limit: RateLimiters,
    pings: HashMap<Uuid, Ping>,
    login_checks: Vec<(Instant, Uuid)>,
    tasks: Vec<Task>,
    cooldowns: HashMap<String, Instant>,
    /// Wrong group passwords per player and when the first was. Kept over a relog.
    wrong_passwords: HashMap<Uuid, (u32, Instant)>,
    /// SVC's `backwards_compatibility`.
    legacy: bool,
}

impl Core {
    fn remove_secret(&mut self, player: &Uuid) {
        if let Some(id) = self.secret_of.remove(player) {
            self.secrets.remove(&id);
        }
    }
    fn version(&self, player: &Uuid) -> i32 {
        self.compatibility.get(player).copied().unwrap_or(-1)
    }
    fn is_compatible(&self, player: &Uuid) -> bool {
        let v = self.version(player);
        v == COMPATIBILITY_VERSION || (self.legacy && legacy::SUPPORTED.contains(&v))
    }
    /// An old client's connection id and version: it sends its player id instead.
    fn legacy_connection(&self, player: &Uuid) -> Option<(Uuid, i32)> {
        let v = self.version(player);
        (self.legacy && legacy::SUPPORTED.contains(&v)).then_some(())?;
        Some((*self.secret_of.get(player)?, v))
    }
    /// CooldownTimer.run: at most one log per key every 10 seconds.
    fn cooldown(&mut self, key: &str) -> bool {
        self.cooldown_for(key, 10)
    }
    fn cooldown_for(&mut self, key: &str, secs: u64) -> bool {
        let now = Instant::now();
        match self.cooldowns.get(key) {
            Some(t) if now - *t < Duration::from_secs(secs) => false,
            _ => {
                self.cooldowns.insert(key.to_owned(), now);
                true
            }
        }
    }
}

pub struct Voice {
    pub config: ServerConfig,
    pub translations: Translations,
    core: Mutex<Core>,
    socket: Arc<UdpSocket>,
    nonce_key: NonceKey,
    running: Arc<AtomicBool>,
    port: u16,
    started: Instant,
}

impl Voice {
    /// Binds the socket and starts the socket and process threads.
    /// `server_port` and `server_ip` come from server.properties.
    pub fn start(config: ServerConfig, translations: Translations, server_port: u16, server_ip: &str, online_mode: bool) -> std::io::Result<Arc<Self>> {
        if !online_mode {
            log::warn!("Server is in offline mode: anyone can claim a player's voice connection");
        }
        if config.backwards_compatibility {
            log::warn!("Backwards compatibility enabled - This is an experimental option and makes voice chat less secure - Use at your own risk!");
        }
        let port = if config.port < 0 {
            log::info!("Voice port set to -1: sharing the game server's port");
            server_port
        } else {
            config.port as u16
        };
        let mut bind = bind_address(&config, server_ip);
        if !bind.is_empty() && bind.parse::<std::net::IpAddr>().is_err() && (bind.as_str(), 0).to_socket_addrs_ok().is_none() {
            log::error!("Failed to parse bind IP address '{bind}'");
            log::info!("Listening on every address instead");
            bind.clear();
        }
        let socket = if bind.is_empty() {
            // shortcut: IPv4 only (std cannot clear IPV6_V6ONLY, Windows sets it), add socket2 for dual-stack if IPv6 clients matter.
            UdpSocket::bind(("0.0.0.0", port))?
        } else {
            UdpSocket::bind((bind.as_str(), port))?
        };
        socket.set_read_timeout(Some(Duration::from_millis(250)))?;
        let local_port = socket.local_addr()?.port();
        if bind.is_empty() {
            log::info!("Voice server listening on UDP port {local_port}");
        } else {
            log::info!("Voice server listening on UDP {bind}:{local_port}");
        }
        let core = Core { udp_limit: RateLimiters::new(MAX_UDP_PACKETS_PER_SECOND), tcp_limit: RateLimiters::new(config.tcp_rate_limit), legacy: config.backwards_compatibility, ..Default::default() };
        let voice = Arc::new(Self {
            core: Mutex::new(core),
            socket: Arc::new(socket),
            nonce_key: NonceKey::random(),
            running: Arc::new(AtomicBool::new(true)),
            port: local_port,
            started: Instant::now(),
            config,
            translations,
        });
        let (tx, rx) = sync_channel(voice.config.packet_queue_size as usize);
        let v = voice.clone();
        std::thread::Builder::new().name("VoiceChatServerThread".into()).spawn(move || v.read_loop(tx))?;
        let v = voice.clone();
        std::thread::Builder::new().name("VoiceChatPacketProcessingThread".into()).spawn(move || v.process_loop(rx))?;
        Ok(voice)
    }

    pub fn backwards_compatibility(&self) -> bool {
        self.config.backwards_compatibility
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn close(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn millis(&self) -> i64 {
        self.started.elapsed().as_millis() as i64
    }

    // ------------------------------------------------------------ UDP side

    fn read_loop(&self, tx: SyncSender<(Vec<u8>, SocketAddr, Instant)>) {
        let mut buf = [0u8; 4096];
        while self.running.load(Ordering::Relaxed) {
            match self.socket.recv_from(&mut buf) {
                Ok((n, addr)) => {
                    if let Err(TrySendError::Full(_)) = tx.try_send((buf[..n].to_vec(), addr, Instant::now())) {
                        if self.core().cooldown("packet_queue_full") {
                            log::warn!("Voice chat packet queue is full ({} packets) - dropping packets", self.config.packet_queue_size);
                        }
                    }
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                // Windows reports ICMP port unreachable from an earlier send as a read error.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(e) => {
                    if self.core().cooldown("socket_protocol_error") {
                        log::warn!("Failed to read packet: {e}");
                    }
                }
            }
        }
    }

    fn process_loop(&self, rx: Receiver<(Vec<u8>, SocketAddr, Instant)>) {
        let mut last_keep_alive = Instant::now();
        let keep_alive = Duration::from_millis(self.config.keep_alive as u64);
        while self.running.load(Ordering::Relaxed) {
            self.check_ping_timeouts();
            if last_keep_alive.elapsed() > keep_alive {
                self.send_keep_alives();
                last_keep_alive = Instant::now();
            }
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok((data, addr, received)) => self.on_datagram(&data, addr, received),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn send_raw(&self, bytes: &[u8], to: SocketAddr) {
        if let Err(e) = self.socket.send_to(bytes, to) {
            log::debug!("Failed to send voice chat packet to {to}: {e}");
        }
    }

    /// NetworkMessage.writeServer: magic byte, then the encrypted payload as a byte array.
    fn send_packet(&self, core: &Core, packet: &VoicePacket, player: &Uuid) {
        let Some(conn) = core.connections.get(player) else { return };
        let Some(secret) = core.secrets.get(&conn.connection_id) else { return };
        self.send_to(secret, packet, conn.address);
    }

    fn send_to(&self, secret: &ConnectionSecret, packet: &VoicePacket, to: SocketAddr) {
        let body = if secret.version == COMPATIBILITY_VERSION {
            secret.secret.encrypt(&packet.encode())
        } else {
            legacy::encrypt(secret.version, &secret.secret, &legacy::outgoing_voice(packet.encode()))
        };
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).byte_array(&body);
        self.send_raw(&w.0, to);
    }

    fn on_datagram(&self, data: &[u8], addr: SocketAddr, received: Instant) {
        let r = &mut ByteReader::new(data);
        let (Ok(MAGIC_BYTE), Ok(id)) = (r.u8(), r.uuid()) else {
            log::debug!("Received invalid packet from {addr}");
            return;
        };
        let mut core = self.core();
        // Old clients send their player id where the connection id goes (SVC's LegacyProtocolV20).
        let legacy = if core.secrets.contains_key(&id) { None } else { core.legacy_connection(&id) };
        let connection_id = legacy.map_or(id, |(c, _)| c);
        let Some(secret) = core.secrets.get(&connection_id) else {
            if connection_id == PING_V1 && self.config.allow_pings {
                // PingHandler: an unencrypted echo of id and timestamp for server list tools.
                if let Ok(payload) = r.byte_array(PING_PAYLOAD_SIZE) {
                    if payload.len() >= PING_PAYLOAD_SIZE {
                        log::debug!("Received ping from {addr}");
                        self.send_raw(&payload[..PING_PAYLOAD_SIZE], addr);
                    }
                }
                return;
            }
            log::debug!("Connection {connection_id} does not have a secret");
            return;
        };
        let Ok(encrypted) = r.byte_array(MAX_VOICE_CHAT_PACKET_SIZE) else {
            log::debug!("Received invalid packet from {addr}");
            return;
        };
        let plain = match legacy {
            Some((_, v)) => legacy::decrypt(v, &secret.secret, &encrypted),
            None => secret.secret.decrypt(&encrypted),
        };
        let Some(plain) = plain else {
            log::debug!("Failed to decrypt packet from {addr}");
            return;
        };
        let player = secret.player;
        let plain = if legacy.is_some() {
            // Old clients can't show a forced mute or deafen, so they're told when they try.
            if let Some(key) = core.states.get(&player).and_then(|s| legacy::forced_state_message(plain.first().copied(), s)) {
                if core.cooldown_for(&format!("{key}{player}"), 30) {
                    core.tasks.push(Task::ActionBar(player, key));
                }
            }
            legacy::translate_incoming_voice(plain, || self.nonce_key.create(&connection_id, &addr))
        } else {
            plain
        };
        let Ok(packet) = VoicePacket::decode(&plain) else {
            if core.cooldown("failed_reading_packet") {
                log::warn!("Failed to read packet from {addr}");
            }
            return;
        };
        if received.elapsed().as_millis() as u64 > packet.ttl() {
            if core.cooldown("ttl") {
                log::warn!("Voice packets are arriving faster than they can be handled; dropping some");
            }
            return;
        }
        match packet {
            VoicePacket::Authenticate => {
                let ack = VoicePacket::AuthenticateAck { nonce: self.nonce_key.create(&connection_id, &addr) };
                let secret = core.secrets.get_mut(&connection_id).unwrap();
                self.send_to(secret, &ack, addr);
                if !secret.authenticated {
                    secret.authenticated = true;
                    log::info!("Voice login accepted for {player}");
                }
                return;
            }
            VoicePacket::ConnectionCheck { nonce } => {
                if !nonce_eq(&self.nonce_key.create(&connection_id, &addr), &nonce) {
                    return;
                }
                if let Some(conn) = core.connections.get(&player) {
                    if conn.address == addr {
                        self.send_packet(&core, &VoicePacket::ConnectionCheckAck, &player);
                    }
                    return;
                }
                core.connections.insert(player, ClientConnection { connection_id, address: addr, last_keep_alive_response: Instant::now() });
                log::info!("Voice connection check passed for {player}");
                if let Some(p) = core.players.get(&player) {
                    log::info!("{} ({player}) is connected to voice chat", p.name);
                }
                // Even if no tick has listed the player yet, or they'd show as disconnected for good.
                core.tasks.push(Task::VoiceConnected(player));
                self.send_packet(&core, &VoicePacket::ConnectionCheckAck, &player);
                return;
            }
            _ => {}
        }
        // getSender: only a validated connection from its own address.
        match core.connections.get(&player) {
            Some(c) if c.address == addr && c.connection_id == connection_id => {}
            _ => return,
        }
        if !core.udp_limit.allow(player) {
            core.connections.remove(&player);
            core.remove_secret(&player);
            core.tasks.push(Task::Kick(player));
            return;
        }
        match packet {
            VoicePacket::Mic { data, sequence_number, whispering } => self.on_mic(&mut core, player, data, sequence_number, whispering),
            VoicePacket::Ping { id, .. } => self.on_pong(&mut core, id),
            VoicePacket::KeepAlive => {
                if let Some(c) = core.connections.get_mut(&player) {
                    c.last_keep_alive_response = Instant::now();
                }
            }
            _ => {}
        }
    }

    fn on_mic(&self, core: &mut Core, sender: Uuid, data: Vec<u8>, sequence_number: i64, whispering: bool) {
        let Some(state) = core.states.get(&sender) else { return };
        if state.force_muted || state.force_disabled || !core.players.contains_key(&sender) {
            return;
        }
        let group = state.group;
        if let Some(group_id) = group {
            let packet = VoicePacket::GroupSound { channel_id: sender, sender, data: data.clone(), sequence_number, category: None };
            let receivers: Vec<Uuid> = core.states.values().filter(|s| s.group == Some(group_id) && s.uuid != sender).map(|s| s.uuid).collect();
            for r in receivers {
                if core.players.contains_key(&r) {
                    self.send_sound(core, r, &packet);
                }
            }
            if core.groups.get(&group_id).is_some_and(|g| g.kind != GroupType::Open) {
                return;
            }
        }
        self.process_proximity(core, sender, group, data, sequence_number, whispering);
    }

    fn process_proximity(&self, core: &mut Core, sender: Uuid, sender_group: Option<Uuid>, data: Vec<u8>, sequence_number: i64, whispering: bool) {
        let distance = if whispering { self.config.whisper_distance } else { self.config.max_voice_distance } as f32;
        // Copied out, not cloned: this runs for every voice packet.
        let Some(&PlayerSnapshot { spectator, camera, eye_position, position, .. }) = core.players.get(&sender) else { return };
        let mut packet = None;
        if spectator {
            if self.config.spectator_player_possession {
                if let Some(target) = camera.filter(|c| *c != sender && core.players.contains_key(c)) {
                    if core.states.contains_key(&target) {
                        let p = VoicePacket::GroupSound { channel_id: sender, sender, data, sequence_number, category: None };
                        self.send_sound(core, target, &p);
                    }
                    return;
                }
            }
            // SVC sends it anyway and its client drops a voice whose player it can't see; ours
            // plays those, and any client could.
            if !self.config.spectator_interaction {
                return;
            }
            packet = Some(VoicePacket::LocationSound { channel_id: sender, sender, location: eye_position, data: data.clone(), sequence_number, distance, category: None });
        }
        let packet = packet.unwrap_or(VoicePacket::PlayerSound { channel_id: sender, sender, data, sequence_number, whispering, distance, category: None });
        let range = self.config.broadcast_range(distance);
        let level = &core.players[&sender].level;
        let receivers: Vec<Uuid> = core
            .players
            .values()
            .filter(|p| p.uuid != sender && p.level == *level && dist_sq(&p.position, &position) <= range * range)
            .map(|p| p.uuid)
            .collect();
        for r in receivers {
            let Some(state) = core.states.get(&r) else { continue };
            if state.group.is_some() && state.group == sender_group {
                continue;
            }
            if state.group.and_then(|g| core.groups.get(&g)).is_some_and(|g| g.kind == GroupType::Isolated) {
                continue;
            }
            self.send_sound(core, r, &packet);
        }
    }

    fn send_sound(&self, core: &mut Core, receiver: Uuid, packet: &VoicePacket) {
        if packet.data_len() > MAX_OPUS_PAYLOAD_SIZE {
            if core.cooldown("packet_data_too_large") {
                log::warn!("Tried to send a packet that's too large ({} bytes > {MAX_OPUS_PAYLOAD_SIZE} bytes)", packet.data_len());
            }
            return;
        }
        if !core.connections.contains_key(&receiver) {
            return;
        }
        let Some(state) = core.states.get(&receiver) else { return };
        if state.disabled_or_force_disabled() || state.disconnected {
            return;
        }
        self.send_packet(core, packet, &receiver);
    }

    fn send_keep_alives(&self) {
        let mut core = self.core();
        let timeout = Duration::from_millis(self.config.keep_alive as u64 * 10);
        let timed_out: Vec<Uuid> = core.connections.iter().filter(|(_, c)| c.last_keep_alive_response.elapsed() >= timeout).map(|(p, _)| *p).collect();
        for player in timed_out {
            core.connections.remove(&player);
            core.remove_secret(&player);
            log::info!("Player {player} timed out");
            match core.players.get(&player) {
                Some(p) => {
                    log::info!("Reconnecting player {}", p.name);
                    core.tasks.push(Task::Reconnect(player));
                }
                None => log::warn!("Reconnecting player {player} failed (Could not find player)"),
            }
            core.tasks.push(Task::VoiceDisconnected(player));
        }
        let players: Vec<Uuid> = core.connections.keys().copied().collect();
        for p in players {
            self.send_packet(&core, &VoicePacket::KeepAlive, &p);
        }
    }

    // ------------------------------------------------------------ pings (/voicechat test)

    fn send_ping(&self, core: &mut Core, id: Uuid, source: Source, player: Uuid, attempt: u32) {
        let timestamp = self.millis();
        self.send_packet(core, &VoicePacket::Ping { id, timestamp }, &player);
        log::info!("Sent ping {id} attempt {attempt}");
        core.pings.insert(id, Ping { source, player, sent: Instant::now(), timestamp, attempt });
    }

    fn on_pong(&self, core: &mut Core, id: Uuid) {
        log::info!("Received pong {id}");
        let Some(ping) = core.pings.remove(&id) else { return };
        let ms = Component::literal(&(self.millis() - ping.timestamp).to_string());
        let text = if ping.attempt <= 1 {
            Component::translatable("message.voicechat.ping_received", &[ms])
        } else {
            Component::translatable("message.voicechat.ping_received_attempt", &[ms, Component::literal(&ping.attempt.to_string())])
        };
        core.tasks.push(Task::Feedback(ping.source, text));
    }

    fn check_ping_timeouts(&self) {
        let mut core = self.core();
        if core.pings.is_empty() {
            return;
        }
        let timed_out: Vec<Uuid> = core.pings.iter().filter(|(_, p)| p.sent.elapsed() >= Duration::from_millis(500)).map(|(id, _)| *id).collect();
        for id in timed_out {
            let ping = core.pings.remove(&id).unwrap();
            if ping.attempt >= 10 || !core.connections.contains_key(&ping.player) {
                core.tasks.push(Task::Feedback(ping.source, Component::translatable("message.voicechat.ping_timed_out", &[Component::literal(&ping.attempt.to_string())])));
            } else {
                core.tasks.push(Task::Feedback(ping.source, Component::translatable("message.voicechat.ping_retry", &[])));
                self.send_ping(&mut core, id, ping.source, ping.player, ping.attempt + 1);
            }
        }
    }

    // ------------------------------------------------------------ main thread

    /// Once per server tick: refresh player positions, run the process thread's hand-offs,
    /// re-check permissions (every 10 ticks, SVC's 500 ms) and the force_voice_chat deadline.
    pub fn tick(&self, game: &mut dyn Game, players: Vec<PlayerSnapshot>, tick: u64) {
        let tasks = {
            let mut core = self.core();
            core.players = players.into_iter().map(|p| (p.uuid, p)).collect();
            std::mem::take(&mut core.tasks)
        };
        for task in tasks {
            match task {
                Task::Kick(p) => {
                    if let Some(name) = game.player_name(p) {
                        log::warn!("{name} sent voice packets too fast");
                        game.kick(p, exceeded_rate());
                    }
                }
                Task::Reconnect(p) => self.initialize_player_connection(game, p),
                Task::VoiceConnected(p) => self.set_disconnected(game, p, false),
                Task::VoiceDisconnected(p) => self.set_disconnected(game, p, true),
                Task::Feedback(source, text) => game.feedback(source, text, false),
                Task::ActionBar(p, key) => game.overlay_message(p, Component::translatable(key, &[])),
            }
        }
        if tick % 10 == 0 {
            let ids: Vec<Uuid> = self.core().states.keys().copied().collect();
            for p in ids {
                if game.player_name(p).is_some() && self.update_forced_state(game, p) {
                    self.broadcast_state(game, p);
                }
            }
        }
        let due: Vec<Uuid> = {
            let mut core = self.core();
            let now = Instant::now();
            let (due, rest) = core.login_checks.drain(..).partition(|(t, _)| *t <= now);
            core.login_checks = rest;
            due.into_iter().map(|(_, p)| p).filter(|p| !core.is_compatible(p)).collect()
        };
        for p in due {
            if game.player_name(p).is_some() {
                let msg = format_s(&self.translations.force_voicechat_kick_message, &[MOD_NAME, MOD_VERSION]);
                game.kick(p, Component::literal(&msg));
            }
        }
    }

    pub fn on_player_logged_in(&self, game: &mut dyn Game, player: Uuid) {
        let name = game.player_name(player).unwrap_or_default();
        self.core().states.insert(player, PlayerState::default_disconnected(player, &name));
        self.update_forced_state(game, player);
        self.broadcast_state(game, player);
        log::debug!("Setting default state of {name}");
        if self.config.force_voice_chat {
            let at = Instant::now() + Duration::from_millis(self.config.login_timeout as u64);
            self.core().login_checks.push((at, player));
        }
    }

    pub fn on_player_logged_out(&self, game: &mut dyn Game, player: Uuid) {
        let name = {
            let mut core = self.core();
            core.compatibility.remove(&player);
            core.tcp_limit.remove(&player);
            core.connections.remove(&player);
            core.remove_secret(&player);
            core.udp_limit.remove(&player);
            core.login_checks.retain(|(_, p)| *p != player);
            // Per-player cooldown keys end with the player's id.
            let id = player.to_string();
            core.cooldowns.retain(|k, _| !k.ends_with(&id));
            core.players.remove(&player).map(|p| p.name)
        };
        self.send_to_all(game, &ToClient::RemovePlayerState(player));
        // After that packet: protocol 18's needs the name, and the game has already forgotten the player.
        self.core().states.remove(&player);
        self.cleanup_groups(game);
        log::info!("Disconnecting client {}", name.or_else(|| game.player_name(player)).unwrap_or_else(|| player.to_string()));
    }

    /// A plugin channel packet from a player. Returns false for an id that is not ours.
    pub fn on_payload(&self, game: &mut dyn Game, player: Uuid, channel_id: &str, body: &[u8]) -> bool {
        // Old clients send only `disabled`: SVC's LegacyUpdateStatePacket, as UpdateStatePacket(false, disabled).
        let translated;
        let (channel_id, body) = match body.first() {
            Some(&disabled) if channel_id == legacy::UPDATE_STATE && self.config.backwards_compatibility => {
                translated = [0, disabled];
                (channel::UPDATE_STATE, &translated[..])
            }
            _ => (channel_id, body),
        };
        if !channel::TO_SERVER.contains(&channel_id) {
            return false;
        }
        let name = game.player_name(player).unwrap_or_default();
        {
            let mut core = self.core();
            if !core.is_compatible(&player) && channel_id != channel::REQUEST_SECRET {
                return true;
            }
            if !core.tcp_limit.allow(player) {
                drop(core);
                log::warn!("Player {name} exceeded packet rate limit");
                game.kick(player, exceeded_rate());
                return true;
            }
        }
        let Ok(packet) = ToServer::decode(channel_id, body) else {
            log::error!("Failed to process packet");
            return true;
        };
        match packet {
            ToServer::RequestSecret { compatibility_version } => {
                log::info!("Received secret request of {name} ({compatibility_version})");
                let compatible = {
                    let mut core = self.core();
                    // A retry as an older version changes nothing once a secret went out in the first one.
                    if !core.secret_of.contains_key(&player) {
                        core.compatibility.insert(player, compatibility_version);
                    }
                    core.is_compatible(&player)
                };
                if !compatible {
                    log::warn!("Connected client {name} has incompatible voice chat version (server={COMPATIBILITY_VERSION}, client={compatibility_version})");
                    game.system_message(player, self.incompatible_message(compatibility_version));
                } else {
                    self.initialize_player_connection(game, player);
                }
            }
            ToServer::UpdateState { muted, disabled } => {
                {
                    let mut core = self.core();
                    let Some(state) = core.states.get_mut(&player) else { return true };
                    if state.disabled == disabled && state.muted == muted {
                        return true;
                    }
                    state.disabled = disabled;
                    state.muted = muted;
                }
                self.broadcast_state(game, player);
                log::debug!("Got state of {name}");
            }
            ToServer::JoinGroup { group, password } => {
                if !self.config.enable_groups {
                    return true;
                }
                if !game.has_permission(player, Permission::Groups) {
                    game.overlay_message(player, Component::translatable("message.voicechat.no_group_permission", &[]));
                    return true;
                }
                self.join_group(game, group, player, password.as_deref());
            }
            ToServer::CreateGroup { name: group_name, password, kind } => {
                if !self.config.enable_groups {
                    return true;
                }
                if !game.has_permission(player, Permission::Groups) {
                    game.overlay_message(player, Component::translatable("message.voicechat.no_group_permission", &[]));
                    return true;
                }
                if !valid_group_name(&group_name) {
                    log::warn!("Player {name} tried to create a group with an invalid name");
                    return true;
                }
                if password.as_deref().is_some_and(|p| !valid_group_password(p)) {
                    log::warn!("Player {name} tried to create a group with an invalid password");
                    return true;
                }
                let group = Group { id: random_v4(), name: group_name, password, persistent: false, hidden: false, kind };
                self.add_group(game, group, Some(player));
            }
            ToServer::LeaveGroup => self.leave_group(game, player),
        }
        true
    }

    fn incompatible_message(&self, client_version: i32) -> Component {
        if client_version <= 6 {
            Component::literal(&format_s(&self.translations.voicechat_not_compatible_message, &[MOD_COMPATIBLE_VERSION, MOD_NAME]))
        } else {
            Component::translatable_fallback(
                "message.voicechat.incompatible_version",
                "Your voice chat mod doesn't match this server.\nInstall version %s of %s.",
                &[Component::literal(MOD_COMPATIBLE_VERSION).bold(), Component::literal(MOD_NAME).bold()],
            )
        }
    }

    pub fn initialize_player_connection(&self, game: &mut dyn Game, player: Uuid) {
        let name = game.player_name(player).unwrap_or_default();
        let (connection_id, secret_bytes) = {
            let mut core = self.core();
            // A reconnect queued for a player who has left since: a secret made now would block their next join.
            if !core.is_compatible(&player) {
                return;
            }
            if core.secret_of.contains_key(&player) {
                if core.cooldown(&format!("already_requested_secret_{player}")) {
                    log::warn!("Player {name} already requested secret - ignoring");
                }
                return;
            }
            let id = random_uuid();
            let secret = Secret::random();
            let bytes = secret.bytes;
            let version = core.version(&player);
            core.secrets.insert(id, ConnectionSecret { player, secret, authenticated: false, version });
            core.secret_of.insert(player, id);
            (id, bytes)
        };
        self.on_compatibility_check_succeeded(game, player);
        let packet = ToClient::Secret(SecretPacket {
            secret: &secret_bytes,
            connection_id,
            server_port: self.port as i32,
            player_uuid: player,
            codec: self.config.codec,
            mtu_size: self.config.mtu_size,
            voice_chat_distance: self.config.max_voice_distance,
            keep_alive: self.config.keep_alive,
            groups_enabled: self.config.enable_groups,
            voice_host: &self.config.voice_host,
            allow_recording: self.config.allow_recording,
        });
        self.send_to_client(game, player, &packet);
        log::info!("Sent secret to {name}");
    }

    /// Initial sync: every state, then every group (no volume categories: those come from
    /// SVC's Java plugin API, which has no counterpart here).
    fn on_compatibility_check_succeeded(&self, game: &mut dyn Game, player: Uuid) {
        let online = game.online_players();
        let (states, groups) = {
            let core = self.core();
            let states: Vec<PlayerState> = core.states.values().filter(|s| online.contains(&s.uuid)).cloned().collect();
            let groups: Vec<ClientGroup> = core.groups.values().map(Group::to_client).collect();
            (states, groups)
        };
        self.send_to_client(game, player, &ToClient::PlayerStates(&states));
        log::debug!("Sending initial states to {player}");
        for g in &groups {
            self.send_to_client(game, player, &ToClient::AddGroup(g));
        }
    }

    fn send_to_client(&self, game: &mut dyn Game, player: Uuid, packet: &ToClient) {
        let version = {
            let core = self.core();
            if !core.is_compatible(&player) {
                return;
            }
            core.version(&player)
        };
        if version == COMPATIBILITY_VERSION {
            game.send_payload(player, packet.channel(), packet.encode());
        } else if let Some((channel, body)) = legacy::translate_outgoing(version, packet, |id| self.core().states.get(&id).map(|s| s.name.clone())) {
            game.send_payload(player, channel, body);
        }
    }

    fn send_to_all(&self, game: &mut dyn Game, packet: &ToClient) {
        let body = packet.encode();
        let online = game.online_players();
        let compatible: Vec<(Uuid, i32)> = {
            let core = self.core();
            online.into_iter().filter(|p| core.is_compatible(p)).map(|p| (p, core.version(&p))).collect()
        };
        for (p, version) in compatible {
            if version == COMPATIBILITY_VERSION {
                game.send_payload(p, packet.channel(), body.clone());
            } else if let Some((channel, legacy_body)) = legacy::translate_outgoing(version, packet, |id| self.core().states.get(&id).map(|s| s.name.clone())) {
                game.send_payload(p, channel, legacy_body);
            }
        }
    }

    fn broadcast_state(&self, game: &mut dyn Game, player: Uuid) {
        let Some(state) = self.core().states.get(&player).cloned() else { return };
        self.send_to_all(game, &ToClient::PlayerState(&state));
    }

    fn set_disconnected(&self, game: &mut dyn Game, player: Uuid, disconnected: bool) {
        {
            let mut core = self.core();
            let Some(state) = core.states.get_mut(&player) else { return };
            state.disconnected = disconnected;
        }
        self.broadcast_state(game, player);
    }

    /// Returns true when the forced state changed.
    fn update_forced_state(&self, game: &mut dyn Game, player: Uuid) -> bool {
        let force_muted = !game.has_permission(player, Permission::Speak);
        let force_disabled = !game.has_permission(player, Permission::Listen);
        let mut core = self.core();
        let Some(state) = core.states.get_mut(&player) else { return false };
        if state.force_muted == force_muted && state.force_disabled == force_disabled {
            return false;
        }
        state.force_muted = force_muted;
        state.force_disabled = force_disabled;
        true
    }

    // ------------------------------------------------------------ groups

    fn set_group(&self, game: &mut dyn Game, player: Uuid, group: Option<Uuid>) {
        {
            let mut core = self.core();
            let Some(state) = core.states.get_mut(&player) else { return };
            state.group = group;
        }
        self.broadcast_state(game, player);
    }

    fn add_group(&self, game: &mut dyn Game, group: Group, player: Option<Uuid>) {
        let switching = player.is_some_and(|p| self.core().states.get(&p).is_some_and(|s| s.group.is_some()));
        let (id, client) = (group.id, group.to_client());
        self.core().groups.insert(id, group);
        self.send_to_all(game, &ToClient::AddGroup(&client));
        let Some(player) = player else { return };
        self.set_group(game, player, Some(id));
        self.send_to_client(game, player, &ToClient::JoinedGroup { group: Some(id), wrong_password: false });
        if switching {
            self.cleanup_groups(game);
        }
    }

    /// False when the password was wrong.
    fn join_group(&self, game: &mut dyn Game, group_id: Uuid, player: Uuid, password: Option<&str>) -> bool {
        let (switching, wrong_password) = {
            let mut core = self.core();
            let Some(group) = core.groups.get(&group_id) else { return true };
            let state = core.states.get(&player);
            if state.is_some_and(|s| s.group == Some(group_id)) {
                return true;
            }
            let switching = state.is_some_and(|s| s.group.is_some());
            let has_password = group.password.is_some();
            let mut wrong = has_password && group.password.as_deref() != password;
            if has_password && password.is_some() {
                core.wrong_passwords.retain(|_, (_, first)| first.elapsed() < WRONG_PASSWORD_WINDOW);
                if core.wrong_passwords.get(&player).is_some_and(|(n, _)| *n >= MAX_WRONG_PASSWORDS) {
                    wrong = true;
                } else if wrong {
                    core.wrong_passwords.entry(player).or_insert((0, Instant::now())).0 += 1;
                }
            }
            (switching, wrong)
        };
        if wrong_password {
            self.send_to_client(game, player, &ToClient::JoinedGroup { group: None, wrong_password: true });
            return false;
        }
        self.set_group(game, player, Some(group_id));
        self.send_to_client(game, player, &ToClient::JoinedGroup { group: Some(group_id), wrong_password: false });
        if switching {
            self.cleanup_groups(game);
        }
        true
    }

    fn leave_group(&self, game: &mut dyn Game, player: Uuid) {
        self.set_group(game, player, None);
        self.send_to_client(game, player, &ToClient::JoinedGroup { group: None, wrong_password: false });
        self.cleanup_groups(game);
    }

    fn cleanup_groups(&self, game: &mut dyn Game) {
        let removed: Vec<Uuid> = {
            let mut core = self.core();
            let used: Vec<Uuid> = core.states.values().filter_map(|s| s.group).collect();
            let unused: Vec<Uuid> = core.groups.values().filter(|g| !g.persistent && !used.contains(&g.id)).map(|g| g.id).collect();
            for id in &unused {
                core.groups.remove(id);
            }
            unused
        };
        for id in removed {
            self.send_to_all(game, &ToClient::RemoveGroup(id));
        }
    }

    /// Group names for tab completion, quoted where the command needs it; `typed` may leave the quote out.
    pub fn group_suggestions(&self, typed: &str) -> Vec<String> {
        let mut names: Vec<String> = self.core().groups.values().map(|g| g.name.clone()).collect();
        names.sort();
        names.dedup();
        names.iter().map(|s| (s, escape_if_required(s))).filter(|(s, quoted)| s.starts_with(typed) || quoted.starts_with(typed)).map(|(_, quoted)| quoted).collect()
    }

    // ------------------------------------------------------------ /voicechat

    /// checkNoVoicechat: true when the command must stop.
    fn check_no_voicechat(&self, game: &mut dyn Game, source: Source) -> bool {
        match source {
            None => {
                game.feedback(source, Component::literal(&self.translations.player_command_message), true);
                true
            }
            Some(p) if !self.core().is_compatible(&p) => {
                let msg = format_s(&self.translations.voicechat_needed_for_command_message, &[MOD_NAME]);
                game.feedback(source, Component::literal(&msg), true);
                true
            }
            _ => false,
        }
    }

    /// `/voicechat` and `/voicechat help`: Brigadier's smart usage of the command tree.
    pub fn cmd_help(&self, game: &mut dyn Game, source: Source) -> i32 {
        if self.check_no_voicechat(game, source) {
            return 0;
        }
        let admin = source.is_some_and(|p| game.has_permission(p, Permission::Admin));
        let mut lines = vec!["[help]"];
        if admin {
            lines.push("[test] <target>");
        }
        lines.extend(["[invite] <target>", "[join] (<group_id>|<group_name>)", "[leave]"]);
        for l in &lines {
            game.feedback(source, Component::literal(&format!("/voicechat {l}")), false);
        }
        lines.len() as i32
    }

    pub fn cmd_test(&self, game: &mut dyn Game, source: Source, target: Uuid) -> i32 {
        if self.check_no_voicechat(game, source) {
            return 0;
        }
        if !self.core().is_compatible(&target) {
            let t = Component::translatable("message.voicechat.player_no_voicechat", &[game.display_name(target), Component::literal(MOD_NAME)]);
            game.feedback(source, t, false);
            return 1;
        }
        let mut core = self.core();
        if !core.connections.contains_key(&target) {
            drop(core);
            game.feedback(source, Component::translatable("message.voicechat.client_not_connected", &[]), false);
            return 1;
        }
        core.tasks.push(Task::Feedback(source, Component::translatable("message.voicechat.sending_ping", &[])));
        self.send_ping(&mut core, random_v4(), source, target, 1);
        core.tasks.push(Task::Feedback(source, Component::translatable("message.voicechat.ping_sent_waiting", &[])));
        1
    }

    pub fn cmd_invite(&self, game: &mut dyn Game, source: Source, target: Uuid) -> i32 {
        if self.check_no_voicechat(game, source) {
            return 0;
        }
        let me = source.unwrap();
        let group = {
            let core = self.core();
            match core.states.get(&me).and_then(|s| s.group) {
                None => None,
                Some(g) => Some(core.groups.get(&g).cloned()),
            }
        };
        let Some(group) = group else {
            game.feedback(source, Component::translatable("message.voicechat.not_in_group", &[]), false);
            return 1;
        };
        let Some(group) = group else { return 1 };
        if !self.core().is_compatible(&target) {
            let t = Component::translatable("message.voicechat.player_no_voicechat", &[game.display_name(target), Component::literal(MOD_NAME)]);
            game.feedback(source, t, false);
            return 1;
        }
        let suffix = group.password.as_deref().map(|p| format!(" {}", escape_if_required(p))).unwrap_or_default();
        let accept = Component::translatable("message.voicechat.accept_invite", &[])
            .run_command(&format!("/voicechat join {}{suffix}", group.id))
            .hover(Component::translatable("message.voicechat.accept_invite.hover", &[]))
            .square_brackets()
            .color("green");
        let invite = Component::translatable("message.voicechat.invite", &[game.display_name(me), Component::literal(&group.name).color("gray"), accept]);
        game.system_message(target, invite);
        game.feedback(source, Component::translatable("message.voicechat.invite_successful", &[game.display_name(target)]), false);
        1
    }

    /// `join <group_id|group_name> [password]`: a UUID-shaped argument is an id, like
    /// Brigadier trying the uuid argument first.
    pub fn cmd_join(&self, game: &mut dyn Game, source: Source, group: &str, password: Option<&str>) -> i32 {
        if self.check_no_voicechat(game, source) {
            return 0;
        }
        let password = password.filter(|p| !p.is_empty());
        if !self.config.enable_groups {
            game.feedback(source, Component::translatable("message.voicechat.groups_disabled", &[]), true);
            return 1;
        }
        let me = source.unwrap();
        if !game.has_permission(me, Permission::Groups) {
            game.feedback(source, Component::translatable("message.voicechat.no_group_permission", &[]), false);
            return 1;
        }
        let found = {
            let core = self.core();
            match Uuid::parse_str(group) {
                Ok(id) => core.groups.get(&id).map(|g| vec![g.clone()]).unwrap_or_default(),
                Err(_) => core.groups.values().filter(|g| g.name == group).cloned().collect(),
            }
        };
        match found.as_slice() {
            [] => game.feedback(source, Component::translatable("message.voicechat.group_does_not_exist", &[]), true),
            [g] => {
                // On a wrong password the client says so itself.
                if self.join_group(game, g.id, me, password) {
                    game.feedback(source, Component::translatable("message.voicechat.join_successful", &[Component::literal(&g.name).color("gray")]), false);
                }
            }
            _ => game.feedback(source, Component::translatable("message.voicechat.group_name_not_unique", &[]), true),
        }
        1
    }

    pub fn cmd_leave(&self, game: &mut dyn Game, source: Source) -> i32 {
        if self.check_no_voicechat(game, source) {
            return 0;
        }
        if !self.config.enable_groups {
            game.feedback(source, Component::translatable("message.voicechat.groups_disabled", &[]), true);
            return 1;
        }
        let me = source.unwrap();
        if !self.core().states.get(&me).is_some_and(|s| s.group.is_some()) {
            game.feedback(source, Component::translatable("message.voicechat.not_in_group", &[]), false);
            return 1;
        }
        self.leave_group(game, me);
        game.feedback(source, Component::translatable("message.voicechat.leave_successful", &[]), false);
        1
    }
}

fn exceeded_rate() -> Component {
    Component::translatable_fallback("disconnect.exceeded_packet_rate", "Sent too many packets", &[])
}

fn dist_sq(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// Server.getBindAddress for a dedicated server.
fn bind_address(config: &ServerConfig, server_ip: &str) -> String {
    let b = config.bind_address.trim();
    if b == "*" {
        return String::new();
    }
    if !b.is_empty() {
        return b.to_owned();
    }
    let ip = server_ip.trim();
    if ip.is_empty() {
        return String::new();
    }
    match (ip, 0u16).to_socket_addrs_ok() {
        Some(a) if a.ip().is_loopback() => String::new(),
        Some(_) => {
            log::info!("Using server-ip as bind address: {ip}");
            ip.to_owned()
        }
        None => {
            log::warn!("Invalid server-ip");
            String::new()
        }
    }
}

trait ResolveOk {
    fn to_socket_addrs_ok(&self) -> Option<SocketAddr>;
}

impl ResolveOk for (&str, u16) {
    fn to_socket_addrs_ok(&self) -> Option<SocketAddr> {
        std::net::ToSocketAddrs::to_socket_addrs(self).ok()?.next()
    }
}
