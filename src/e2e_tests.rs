//! End-to-end: a fake SVC client talks to the voice server over real UDP: secret, authenticate,
//! connection check, then a mic packet reaches a nearby player and not a far one.

use crate::config::{ServerConfig, Translations};
use crate::proto::*;
use crate::secret::Secret;
use crate::server::{Game, Permission, PlayerSnapshot, Source, Voice};
use crate::text::Component;
use std::net::UdpSocket;
use std::time::Duration;
use uuid::Uuid;

#[derive(Default)]
struct FakeGame {
    players: Vec<Uuid>,
    sent: Vec<(Uuid, String, Vec<u8>)>,
    feedback: Vec<String>,
    kicked: Vec<Uuid>,
}

impl Game for FakeGame {
    fn online_players(&self) -> Vec<Uuid> {
        self.players.clone()
    }
    fn player_name(&self, p: Uuid) -> Option<String> {
        self.players.contains(&p).then(|| format!("P{}", p.as_u128()))
    }
    fn display_name(&self, p: Uuid) -> Component {
        Component::literal(&format!("P{}", p.as_u128()))
    }
    fn has_permission(&mut self, _: Uuid, perm: Permission) -> bool {
        perm != Permission::Admin
    }
    fn send_payload(&mut self, p: Uuid, ch: &str, body: Vec<u8>) {
        self.sent.push((p, ch.to_owned(), body));
    }
    fn system_message(&mut self, _: Uuid, t: Component) {
        self.feedback.push(t.key().to_owned());
    }
    fn overlay_message(&mut self, _: Uuid, t: Component) {
        self.feedback.push(t.key().to_owned());
    }
    fn kick(&mut self, p: Uuid, _: Component) {
        self.kicked.push(p);
    }
    fn feedback(&mut self, _: Source, t: Component, _: bool) {
        self.feedback.push(t.key().to_owned());
    }
}

struct Client {
    socket: UdpSocket,
    secret: Secret,
    connection_id: Uuid,
}

impl Client {
    fn connect(game: &mut FakeGame, voice: &Voice, me: Uuid) -> Self {
        let mut w = Writer::default();
        w.i32(COMPATIBILITY_VERSION);
        voice.on_payload(game, me, channel::REQUEST_SECRET, &w.0);
        let (_, _, body) = game.sent.iter().rev().find(|(p, ch, _)| *p == me && ch == channel::SECRET).expect("secret sent");
        let r = &mut ByteReader::new(body);
        let secret = Secret::new(r.bytes(16).unwrap().try_into().unwrap());
        let connection_id = r.uuid().unwrap();
        assert_eq!(r.i32().unwrap(), voice.port() as i32);
        assert_eq!(r.uuid().unwrap(), me);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        socket.connect(("127.0.0.1", voice.port())).unwrap();
        let c = Self { socket, secret, connection_id };
        c.send(&VoicePacket::Authenticate);
        let VoicePacket::AuthenticateAck { nonce } = c.recv() else { panic!("expected auth ack") };
        c.send(&VoicePacket::ConnectionCheck { nonce });
        assert_eq!(c.recv(), VoicePacket::ConnectionCheckAck);
        c
    }
    fn send(&self, p: &VoicePacket) {
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).uuid(&self.connection_id).byte_array(&self.secret.encrypt(&p.encode()));
        self.socket.send(&w.0).unwrap();
    }
    fn recv(&self) -> VoicePacket {
        loop {
            let mut buf = [0u8; 4096];
            let n = self.socket.recv(&mut buf).expect("packet from server");
            let r = &mut ByteReader::new(&buf[..n]);
            assert_eq!(r.u8().unwrap(), MAGIC_BYTE);
            let plain = self.secret.decrypt(&r.byte_array(MAX_VOICE_CHAT_PACKET_SIZE).unwrap()).unwrap();
            let p = VoicePacket::decode(&plain).unwrap();
            if p != VoicePacket::KeepAlive {
                return p;
            }
        }
    }
}

fn snap(id: Uuid, x: f64) -> PlayerSnapshot {
    PlayerSnapshot { uuid: id, name: format!("P{}", id.as_u128()), level: "minecraft:overworld".into(), position: [x, 64.0, 0.0], eye_position: [x, 65.6, 0.0], spectator: false, camera: None }
}

#[test]
fn mic_audio_reaches_nearby_player_only() {
    let dir = std::env::temp_dir().join(format!("svc-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("voicechat-server.properties"), "port=0\n").unwrap();
    let config = ServerConfig::load(&dir.join("voicechat-server.properties"));
    let voice = Voice::start(config, Translations::load(&dir.join("translations.properties")), 25565, "", true).unwrap();

    let (a, b, far) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let mut game = FakeGame { players: vec![a, b, far], ..Default::default() };
    for p in [a, b, far] {
        voice.on_player_logged_in(&mut game, p);
    }
    voice.tick(&mut game, vec![snap(a, 0.0), snap(b, 10.0), snap(far, 500.0)], 1);
    let ca = Client::connect(&mut game, &voice, a);
    let cb = Client::connect(&mut game, &voice, b);
    let cfar = Client::connect(&mut game, &voice, far);
    std::thread::sleep(Duration::from_millis(50));
    voice.tick(&mut game, vec![snap(a, 0.0), snap(b, 10.0), snap(far, 500.0)], 2);
    // The connect hand-off broadcast "connected" states.
    assert!(game.sent.iter().any(|(_, ch, body)| ch == channel::PLAYER_STATE && PlayerState::read(&mut ByteReader::new(body)).is_ok_and(|s| s.uuid == a && !s.disconnected)));

    ca.send(&VoicePacket::Mic { data: vec![1, 2, 3], sequence_number: 7, whispering: false });
    match cb.recv() {
        VoicePacket::PlayerSound { sender, data, sequence_number, distance, whispering, .. } => {
            assert_eq!((sender, data, sequence_number, distance, whispering), (a, vec![1, 2, 3], 7, 48.0, false));
        }
        other => panic!("unexpected {other:?}"),
    }
    cfar.socket.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut buf = [0u8; 4096];
    loop {
        match cfar.socket.recv(&mut buf) {
            Err(_) => break,
            Ok(n) => {
                let r = &mut ByteReader::new(&buf[..n]);
                r.u8().unwrap();
                let p = VoicePacket::decode(&cfar.secret.decrypt(&r.byte_array(4096).unwrap()).unwrap()).unwrap();
                assert_eq!(p, VoicePacket::KeepAlive, "far player must not hear");
            }
        }
    }

    // Groups: B creates an isolated group, A joins; A's audio now arrives as group sound.
    let mut w = Writer::default();
    w.utf("Team", 24).bool(false).i16(2);
    voice.on_payload(&mut game, b, channel::CREATE_GROUP, &w.0);
    let group = game.sent.iter().rev().find(|(p, ch, _)| *p == b && ch == channel::JOINED_GROUP).map(|(_, _, body)| ByteReader::new(&body[1..]).uuid().unwrap()).unwrap();
    assert_eq!(voice.cmd_join(&mut game, Some(a), "Team", None), 1);
    ca.send(&VoicePacket::Mic { data: vec![9], sequence_number: 8, whispering: false });
    assert_eq!(cb.recv(), VoicePacket::GroupSound { channel_id: a, sender: a, data: vec![9], sequence_number: 8, category: None });
    assert_eq!(voice.cmd_leave(&mut game, Some(a)), 1);
    let _ = group;

    voice.close();
    let _ = std::fs::remove_dir_all(dir);
}

/// A 2.5.x (protocol 18, AES-CBC) or 2.6.x (protocol 20) client: its player id where the
/// connection id goes, no nonces.
struct OldClient {
    socket: UdpSocket,
    secret: Secret,
    me: Uuid,
    version: i32,
}

impl OldClient {
    fn connect(game: &mut FakeGame, voice: &Voice, me: Uuid, version: i32) -> Self {
        let mut w = Writer::default();
        w.i32(version);
        voice.on_payload(game, me, channel::REQUEST_SECRET, &w.0);
        let (_, _, body) = game.sent.iter().rev().find(|(p, ch, _)| *p == me && ch == channel::SECRET).expect("secret sent");
        let r = &mut ByteReader::new(body);
        let secret = Secret::new(r.bytes(16).unwrap().try_into().unwrap());
        // No connection id in the old secret packet.
        assert_eq!(r.i32().unwrap(), voice.port() as i32);
        assert_eq!(r.uuid().unwrap(), me);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        socket.connect(("127.0.0.1", voice.port())).unwrap();
        let c = Self { socket, secret, me, version };
        // Old authenticate packets carry the player id and secret; the server ignores them.
        let mut auth = vec![0x5];
        auth.extend_from_slice(me.as_bytes());
        c.send_raw(&auth);
        assert_eq!(c.recv_raw(), vec![0x6], "auth ack without a nonce");
        c.send_raw(&[0x9]);
        assert_eq!(VoicePacket::decode(&c.recv_raw()), Ok(VoicePacket::ConnectionCheckAck));
        c
    }
    fn send_raw(&self, plain: &[u8]) {
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).uuid(&self.me).byte_array(&crate::legacy::encrypt(self.version, &self.secret, plain));
        self.socket.send(&w.0).unwrap();
    }
    fn recv_raw(&self) -> Vec<u8> {
        loop {
            let mut buf = [0u8; 4096];
            let n = self.socket.recv(&mut buf).expect("packet from server");
            let r = &mut ByteReader::new(&buf[..n]);
            assert_eq!(r.u8().unwrap(), MAGIC_BYTE);
            let plain = crate::legacy::decrypt(self.version, &self.secret, &r.byte_array(MAX_VOICE_CHAT_PACKET_SIZE).unwrap()).expect("decrypts");
            if plain != VoicePacket::KeepAlive.encode() {
                return plain;
            }
        }
    }
}

#[test]
fn old_clients_join_with_backwards_compatibility() {
    let dir = std::env::temp_dir().join(format!("svc-e2e-legacy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("voicechat-server.properties"), "port=0\nbackwards_compatibility=true\n").unwrap();
    let config = ServerConfig::load(&dir.join("voicechat-server.properties"));
    let voice = Voice::start(config, Translations::load(&dir.join("translations.properties")), 25565, "", true).unwrap();

    let (a, v18, v20) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let mut game = FakeGame { players: vec![a, v18, v20], ..Default::default() };
    for p in [a, v18, v20] {
        voice.on_player_logged_in(&mut game, p);
    }
    let snaps = || vec![snap(a, 0.0), snap(v18, 5.0), snap(v20, 10.0)];
    voice.tick(&mut game, snaps(), 1);
    let ca = Client::connect(&mut game, &voice, a);
    let c18 = OldClient::connect(&mut game, &voice, v18, 18);
    let c20 = OldClient::connect(&mut game, &voice, v20, 20);
    std::thread::sleep(Duration::from_millis(50));
    voice.tick(&mut game, snaps(), 2);
    // Protocol 18 gets states on its own channel; 20 on today's, in the old layout.
    assert!(game.sent.iter().any(|(p, ch, _)| *p == v18 && ch == crate::legacy::PLAYER_STATE_V18));
    assert!(game.sent.iter().any(|(p, ch, _)| *p == v20 && ch == channel::PLAYER_STATE));
    assert!(!game.sent.iter().any(|(p, ch, _)| *p == a && ch == crate::legacy::PLAYER_STATE_V18));

    ca.send(&VoicePacket::Mic { data: vec![1, 2], sequence_number: 3, whispering: false });
    for c in [&c18, &c20] {
        match VoicePacket::decode(&c.recv_raw()) {
            Ok(VoicePacket::PlayerSound { sender, data, .. }) => assert_eq!((sender, data), (a, vec![1, 2])),
            other => panic!("unexpected {other:?}"),
        }
    }
    // And the other way: the old client talks, today's client hears it.
    c18.send_raw(&VoicePacket::Mic { data: vec![4], sequence_number: 1, whispering: false }.encode());
    assert!(matches!(ca.recv(), VoicePacket::PlayerSound { sender, .. } if sender == v18));

    // update_state from an old client: only `disabled`.
    voice.on_payload(&mut game, v20, crate::legacy::UPDATE_STATE, &[1]);
    let states = game.sent.iter().rev().find(|(p, ch, _)| *p == a && ch == channel::PLAYER_STATE).map(|(_, _, b)| PlayerState::read(&mut ByteReader::new(b)).unwrap()).unwrap();
    assert_eq!((states.uuid, states.disabled, states.muted), (v20, true, false));

    voice.close();
    let _ = std::fs::remove_dir_all(dir);
}
