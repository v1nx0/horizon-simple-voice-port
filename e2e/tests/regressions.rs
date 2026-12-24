//! Bugs that were found and fixed, each as a test of the right behaviour.

use mod_voicechat_client::audio::FRAME;
use mod_voicechat_client::config::Activation;
use mod_voicechat_client::proto::*;
use mod_voicechat_client::secret::Secret;
use mod_voicechat_client::voice::{MicSettings, Session};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;
use voicechat_e2e::config::{ServerConfig, Translations};
use voicechat_e2e::server::{Game, Permission, PlayerSnapshot, Source, Voice};
use voicechat_e2e::text::Component;

#[derive(Default)]
struct FakeGame {
    players: Vec<Uuid>,
    sent: Vec<(Uuid, String, Vec<u8>)>,
    feedback: Vec<String>,
}

impl Game for FakeGame {
    fn online_players(&self) -> Vec<Uuid> { self.players.clone() }
    fn player_name(&self, p: Uuid) -> Option<String> { self.players.contains(&p).then(|| format!("P{}", p.as_u128())) }
    fn display_name(&self, p: Uuid) -> Component { Component::literal(&format!("P{}", p.as_u128())) }
    fn has_permission(&mut self, _: Uuid, _: Permission) -> bool { true }
    fn send_payload(&mut self, p: Uuid, ch: &str, body: Vec<u8>) { self.sent.push((p, ch.to_owned(), body)); }
    fn system_message(&mut self, _: Uuid, t: Component) { self.feedback.push(t.key().to_owned()); }
    fn overlay_message(&mut self, _: Uuid, t: Component) { self.feedback.push(t.key().to_owned()); }
    fn kick(&mut self, _: Uuid, _: Component) {}
    fn feedback(&mut self, _: Source, t: Component, _: bool) { self.feedback.push(t.key().to_owned()); }
}

fn snap(id: Uuid) -> PlayerSnapshot {
    PlayerSnapshot { uuid: id, name: format!("P{}", id.as_u128()), level: "overworld".into(), position: [0.0, 64.0, 0.0], eye_position: [0.0, 65.6, 0.0], spectator: false, camera: None }
}

/// The client's default audio settings.
fn mic() -> MicSettings {
    MicSettings { muted: false, disabled: false, activation: Activation::Voice, threshold_db: -50.0, voice_deactivation_delay: 25, ptt_deactivation_delay: 5, gain_db: 0.0, output_buffer: 5, packet_threshold: 3, denoise: false, vad: false, agc: false }
}

fn server(name: &str) -> Arc<Voice> {
    server_with(name, "")
}

fn server_with(name: &str, settings: &str) -> Arc<Voice> {
    let dir = std::env::temp_dir().join(format!("vc-bugs-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("s.properties"), format!("port=0\n{settings}")).unwrap();
    let v = Voice::start(ServerConfig::load(&dir.join("s.properties")), Translations::load(&dir.join("t.properties")), 25565, "", true).unwrap();
    let _ = std::fs::remove_dir_all(dir);
    v
}

fn ask(v: &Voice, g: &mut FakeGame, p: Uuid, packet: ToServer) {
    v.on_payload(g, p, packet.channel(), &packet.encode());
}

fn secret_for(g: &FakeGame, p: Uuid) -> InitData {
    InitData::decode(&g.sent.iter().rev().find(|(to, ch, _)| *to == p && ch == channel::SECRET).expect("secret sent").2).unwrap()
}

/// A bare voice server for one session, so the test decides exactly what arrives and when.
struct Peer { socket: UdpSocket, to: SocketAddr, key: Secret }

impl Peer {
    fn new(keep_alive: i32) -> (Session, Self) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let init = InitData { secret: [7; 16], connection_id: Uuid::from_u128(1), server_port: 0, player_uuid: Uuid::from_u128(2), codec: Codec::Voip, mtu_size: 1275, voice_chat_distance: 48.0, keep_alive, groups_enabled: true, voice_host: String::new(), allow_recording: true, legacy: false, cbc: false, no_channel_ids: false };
        let s = Session::connect(init, socket.local_addr().unwrap(), mic()).unwrap();
        let (_, to) = socket.recv_from(&mut [0; 4096]).unwrap();
        let p = Self { socket, to, key: Secret::new([7; 16]) };
        p.send(&VoicePacket::AuthenticateAck { nonce: [0; 16] });
        p.send(&VoicePacket::ConnectionCheckAck);
        let t = Instant::now();
        while !s.is_connected() {
            assert!(t.elapsed() < Duration::from_secs(5));
            p.send(&VoicePacket::ConnectionCheckAck);
            std::thread::sleep(Duration::from_millis(20));
        }
        (s, p)
    }
    fn send(&self, p: &VoicePacket) {
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).byte_array(&self.key.encrypt(&p.encode()));
        let _ = self.socket.send_to(&w.0, self.to);
    }
    fn sound(&self, ch: u128, seq: i64, data: &[u8]) {
        let id = Uuid::from_u128(ch);
        self.send(&VoicePacket::GroupSound { channel_id: id, sender: id, data: data.to_vec(), sequence_number: seq, category: None });
    }
    /// Real Opus frames: the session's own microphone path encodes a noisy tone.
    fn opus(&self, s: &Session) -> Vec<Vec<u8>> {
        let (mut out, mut seed, tx) = (Vec::new(), 1u32, s.mic_sender());
        while out.len() < 25 {
            let frame = (0..FRAME).map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                0.3 * (i as f32 * 0.03).sin() + (seed >> 16) as f32 / 65536.0 * 0.1
            }).collect();
            tx.send(frame).unwrap();
            let mut buf = [0; 4096];
            while let Ok((n, _)) = self.socket.recv_from(&mut buf) {
                let r = &mut ByteReader::new(&buf[..n]);
                let (_, _, body) = (r.u8().unwrap(), r.uuid().unwrap(), r.byte_array(2048).unwrap());
                if let Ok(VoicePacket::Mic { data, .. }) = VoicePacket::decode(&self.key.decrypt(&body).unwrap()) {
                    out.push(data);
                    break;
                }
            }
        }
        out
    }
}

/// Many clients at once, each at a real game's pace: 20 ticks/s, a 10 ms speaker callback and
/// TALKERS people (10 by default) talking at 50 packets/s each, spread out in time.
#[test]
#[ignore = "slow: a minute; run after touching locks in client/src/voice.rs"]
fn game_tick_never_freezes() {
    const CLIENTS: usize = 40;
    const SECS: u64 = 45;
    let talkers: u32 = std::env::var("TALKERS").map_or(10, |v| v.parse().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let beats: Vec<Arc<AtomicU64>> = (0..CLIENTS).map(|_| Arc::default()).collect();
    let (t0, mut mixers) = (Instant::now(), Vec::new());
    for beat in &beats {
        let (s, peer) = Peer::new(1000);
        let data = peer.opus(&s);
        let s = Arc::new(s);
        let end = stop.clone();
        std::thread::spawn(move || {
            let (start, mut n) = (Instant::now(), 0u32);
            while !end.load(SeqCst) {
                let seq = n / talkers;
                peer.sound(10 + (n % talkers) as u128, seq as i64, &data[seq as usize % data.len()]);
                n += 1;
                std::thread::sleep((start + Duration::from_millis(20) * n / talkers).saturating_duration_since(Instant::now()));
            }
        });
        mixers.push(s.mixer.clone());
        let (m, end) = (s.mixer.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut out = vec![0.0; 960];
            while !end.load(SeqCst) {
                m.lock().unwrap().fill(&mut out, 2, 48_000);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let (beat, end) = (beat.clone(), stop.clone());
        // Not at the same moment as the first voices: that alone would collide.
        std::thread::sleep(Duration::from_millis(437));
        std::thread::spawn(move || while !end.load(SeqCst) {
            s.update_positions([0.0; 3], 0.0, 1.0, true, |_| None, |_, _| 1.0);
            beat.store(t0.elapsed().as_millis() as u64, SeqCst);
            std::thread::sleep(Duration::from_millis(50));
        });
    }
    let begin = Instant::now();
    std::thread::sleep(Duration::from_secs(SECS));
    let now = t0.elapsed().as_millis() as u64;
    let mut frozen: Vec<u64> = beats.iter().map(|b| b.load(SeqCst)).filter(|b| now - b > 3000).map(|b| b / 1000).collect();
    frozen.sort();
    // A lock cycle, not a slow computer: the frozen clients' mixers stay locked for good.
    let held = mixers.iter().filter(|m| (0..200).all(|_| { std::thread::sleep(Duration::from_millis(1)); m.try_lock().is_err() })).count();
    stop.store(true, SeqCst);
    println!("{CLIENTS} clients, {talkers} talkers, {:?}: {} frozen ({held} mixers locked for good), last tick at second {frozen:?}", begin.elapsed(), frozen.len());
    assert!(frozen.is_empty(), "{} of {CLIENTS} clients froze", frozen.len());
}

/// Plays a sentence of 50 frames whose packets pause for `gap` before the last three, then
/// returns how much of it is still unplayed a second after it ended.
fn left_over(gap: Duration) -> bool {
    let (s, peer) = Peer::new(1000);
    let data = peer.opus(&s);
    let (m, stop) = (s.mixer.clone(), Arc::new(AtomicBool::new(false)));
    let end = stop.clone();
    let speaker = std::thread::spawn(move || {
        let (start, mut n, mut out) = (Instant::now(), 0u32, vec![0.0; 960]);
        while !end.load(SeqCst) {
            m.lock().unwrap().fill(&mut out, 2, 48_000);
            n += 1;
            std::thread::sleep((start + Duration::from_millis(10) * n).saturating_duration_since(Instant::now()));
        }
    });
    let start = Instant::now();
    for i in 0..50u32 {
        let late = if i >= 47 { gap } else { Duration::ZERO };
        std::thread::sleep((start + Duration::from_millis(20) * i + late).saturating_duration_since(Instant::now()));
        peer.sound(9, i as i64, &data[i as usize % data.len()]);
        s.update_positions([0.0; 3], 0.0, 1.0, true, |_| None, |_, _| 1.0);
    }
    peer.sound(9, 50, &[]);
    std::thread::sleep(Duration::from_secs(1));
    let stuck = s.is_speaking(Uuid::from_u128(9));
    stop.store(true, SeqCst);
    speaker.join().unwrap();
    stuck
}

#[test]
fn a_sentence_plays_to_its_end() {
    let run: Vec<_> = [0, 50, 150, 200, 300].map(|ms| (ms, std::thread::spawn(move || left_over(Duration::from_millis(ms))))).into();
    let stuck: Vec<_> = run.into_iter().map(|(ms, t)| (ms, t.join().unwrap())).collect();
    println!("network pause (ms) near the end, still 'talking' a second later: {stuck:?}");
    assert!(stuck.iter().all(|(_, s)| !s), "{stuck:?}");
}

/// The client's network drops for a while. Real client session and real server, with a relay between.
#[test]
fn the_group_is_known_again_after_a_timeout() {
    let v = server("group");
    let me = Uuid::from_u128(1);
    let mut g = FakeGame { players: vec![me], ..Default::default() };
    v.on_player_logged_in(&mut g, me);
    v.tick(&mut g, vec![snap(me)], 1);
    ask(&v, &mut g, me, ToServer::RequestSecret { compatibility_version: 21 });
    let init = secret_for(&g, me);
    let relay = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (at, port, cut) = (relay.local_addr().unwrap(), v.port(), Arc::new(AtomicBool::new(false)));
    let off = cut.clone();
    std::thread::spawn(move || {
        let (srv, mut client, mut buf): (SocketAddr, _, _) = (([127, 0, 0, 1], port).into(), None, [0; 4096]);
        while let Ok((n, from)) = relay.recv_from(&mut buf) {
            if off.load(SeqCst) { continue; }
            if from != srv { client = Some(from); }
            let to = if from == srv { client } else { Some(srv) };
            if let Some(to) = to { let _ = relay.send_to(&buf[..n], to); }
        }
    });
    let s = Session::connect(init, at, mic()).unwrap();
    let t = Instant::now();
    while !s.is_connected() { assert!(t.elapsed() < Duration::from_secs(5)); std::thread::sleep(Duration::from_millis(10)); }
    ask(&v, &mut g, me, ToServer::CreateGroup { name: "Team".into(), password: None, kind: GroupType::Normal });
    assert!(g.sent.iter().any(|(_, ch, _)| ch == channel::JOINED_GROUP), "creating a group answers normally");
    g.sent.clear();
    cut.store(true, SeqCst);
    let (t, mut client_at, mut server_at, mut tick) = (Instant::now(), None, None, 2);
    while t.elapsed() < Duration::from_secs(14) && server_at.is_none() {
        v.tick(&mut g, vec![snap(me)], tick);
        tick += 1;
        if client_at.is_none() && s.timed_out() {
            // What the client does then: forget everything (`Client::reset`) and ask again.
            client_at = Some(t.elapsed());
            g.sent.clear();
            ask(&v, &mut g, me, ToServer::RequestSecret { compatibility_version: 21 });
        }
        if g.sent.iter().any(|(_, ch, _)| ch == channel::SECRET) { server_at = Some(t.elapsed()); }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("client gave up after {client_at:?}, server sent a new secret after {server_at:?}");
    let read: Vec<_> = g.sent.iter().filter_map(|(_, ch, b)| FromServer::decode(ch, b, 21).ok().flatten()).collect();
    let still_in = read.iter().any(|m| matches!(m, FromServer::PlayerStates(all) if all.iter().any(|s| s.uuid == me && s.group.is_some())));
    println!("server still has us in the group: {still_in}");
    v.close();
    // `Client::set_own` reads our group from that state.
    assert!(client_at.is_some() && server_at.is_some() && still_in, "the client can't learn its group again");
}

#[test]
fn a_late_second_request_does_not_break_voice() {
    // The server stalls over 5 s while joining, so the client's 21 and its retry as 20 are both waiting.
    let answers = [&[21][..], &[21, 20]].map(|versions| {
        let v = server(&format!("late{}", versions.len()));
        let me = Uuid::from_u128(1);
        let mut g = FakeGame { players: vec![me], ..Default::default() };
        v.on_player_logged_in(&mut g, me);
        for &compatibility_version in versions {
            ask(&v, &mut g, me, ToServer::RequestSecret { compatibility_version });
        }
        let _ = secret_for(&g, me);
        g.sent.clear();
        ask(&v, &mut g, me, ToServer::UpdateState { muted: true, disabled: false });
        ask(&v, &mut g, me, ToServer::CreateGroup { name: "Team".into(), password: None, kind: GroupType::Normal });
        v.close();
        println!("asked as {versions:?}: {} answers to muting and creating a group, chat {:?}", g.sent.len(), g.feedback);
        g.sent.len()
    });
    assert!(answers[0] > 0 && answers[1] > 0, "{answers:?}");
}

#[test]
fn a_settings_file_that_is_not_utf8_survives() {
    let dir = std::env::temp_dir().join(format!("vc-bugs-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // "Müsli" as Windows-1252, as an old editor or program saves it.
    let text = b"port=30000\nvoice_host=voice.example.com\n# M\xFCsli\n";
    std::fs::write(dir.join("a.properties"), text).unwrap();
    let c = ServerConfig::load(&dir.join("a.properties"));
    std::fs::write(dir.join("b.properties"), text).unwrap();
    mod_voicechat_client::props::set(&dir.join("b.properties"), "muted", "true");
    let after = String::from_utf8_lossy(&std::fs::read(dir.join("b.properties")).unwrap()).into_owned();
    println!("port 30000 became {}, voice_host {:?}; after saving one value the file is {after:?}", c.port, c.voice_host);
    let _ = std::fs::remove_dir_all(dir);
    assert!(c.port == 30000 && after.contains("port=30000"));
}

#[test]
fn a_wrong_password_is_not_a_success() {
    let v = server("pw");
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let mut g = FakeGame { players: vec![a, b], ..Default::default() };
    for p in [a, b] {
        v.on_player_logged_in(&mut g, p);
        ask(&v, &mut g, p, ToServer::RequestSecret { compatibility_version: 21 });
    }
    ask(&v, &mut g, a, ToServer::CreateGroup { name: "Team".into(), password: Some("right".into()), kind: GroupType::Normal });
    g.feedback.clear();
    v.cmd_join(&mut g, Some(b), "Team", Some("wrong"));
    v.close();
    println!("feedback: {:?}", g.feedback);
    assert!(!g.feedback.iter().any(|k| k.ends_with("join_successful")));
}

#[test]
fn group_passwords_cant_be_guessed_fast() {
    let v = server("guess");
    let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let mut g = FakeGame { players: vec![a, b, c], ..Default::default() };
    for p in [a, b, c] {
        v.on_player_logged_in(&mut g, p);
        ask(&v, &mut g, p, ToServer::RequestSecret { compatibility_version: 21 });
    }
    ask(&v, &mut g, a, ToServer::CreateGroup { name: "Team".into(), password: Some("right".into()), kind: GroupType::Normal });
    let id = g.sent.iter().find_map(|(_, ch, b)| if ch == channel::JOINED_GROUP { ByteReader::new(&b[1..]).uuid().ok() } else { None }).unwrap();
    let joined = |g: &FakeGame, p: Uuid| g.sent.iter().any(|(to, ch, b)| *to == p && ch == channel::JOINED_GROUP && b[0] == 1);
    // The menu's packets and the command count together.
    for n in 0..5 {
        if n % 2 == 0 {
            v.cmd_join(&mut g, Some(b), "Team", Some("wrong"));
        } else {
            ask(&v, &mut g, b, ToServer::JoinGroup { group: id, password: Some("wrong".into()) });
        }
    }
    v.cmd_join(&mut g, Some(b), "Team", Some("right"));
    // Leaving the server and coming back doesn't start over.
    v.on_player_logged_out(&mut g, b);
    v.on_player_logged_in(&mut g, b);
    ask(&v, &mut g, b, ToServer::RequestSecret { compatibility_version: 21 });
    v.cmd_join(&mut g, Some(b), "Team", Some("right"));
    assert!(!joined(&g, b), "guesses past the limit don't get in");
    // Someone else, with a few typos, isn't held up.
    for pw in ["rihgt", "rigth", "roght", "rught", "right"] {
        v.cmd_join(&mut g, Some(c), "Team", Some(pw));
    }
    assert!(joined(&g, c));
    // Nor is the first one, once the window is over.
    std::thread::sleep(Duration::from_millis(30_100));
    v.cmd_join(&mut g, Some(b), "Team", Some("right"));
    assert!(joined(&g, b));
    v.close();
}

#[test]
fn group_names_complete_with_or_without_the_quote() {
    let v = server("tab");
    let mut g = FakeGame::default();
    for (n, name) in ["Team!", "Team", "My Team"].into_iter().enumerate() {
        let p = Uuid::from_u128(n as u128 + 1);
        g.players.push(p);
        v.on_player_logged_in(&mut g, p);
        ask(&v, &mut g, p, ToServer::RequestSecret { compatibility_version: 21 });
        ask(&v, &mut g, p, ToServer::CreateGroup { name: name.into(), password: None, kind: GroupType::Normal });
    }
    assert_eq!(v.group_suggestions("Te"), ["Team", "\"Team!\""]);
    assert_eq!(v.group_suggestions("\"Te"), ["\"Team!\""]);
    assert_eq!(v.group_suggestions("My"), ["\"My Team\""]);
    assert_eq!(v.group_suggestions("").len(), 3);
    v.close();
}

/// A 2.6.x server's player states before its secret, while we still expect today's layout.
#[test]
fn an_old_player_state_is_never_read_as_a_new_one() {
    for last in 0..=255u8 {
        for name in ["Abc", "Steve_12345", "SixteenCharsName"] {
            for flags in 0..8u8 {
                let mut id = [0x5A; 16];
                (id[0], id[15]) = (last.wrapping_mul(31), last);
                let (id, group) = (Uuid::from_bytes(id), (flags & 4 != 0).then(|| Uuid::from_u128(7)));
                let mut w = Writer::default();
                w.bool(flags & 1 != 0).bool(flags & 2 != 0).uuid(&id).utf(name, 256).bool(group.is_some());
                if let Some(g) = &group {
                    w.uuid(g);
                }
                assert!(matches!(FromServer::decode_either(channel::PLAYER_STATE, &w.0, 21), Ok(Some(FromServer::PlayerState(s))) if s.uuid == id && s.name == name && s.group == group), "{id} {name} {flags}");
            }
        }
    }
}

/// A server can list a player without a name (a fake player, or one still logging in).
#[test]
fn a_nameless_player_does_not_hide_the_others() {
    let all: Vec<_> = ["Alex", "", "Steve"].iter().enumerate().map(|(i, n)| PlayerState::default_disconnected(Uuid::from_u128(i as u128 + 1), n)).collect();
    let (mut new, mut old) = (Writer::default(), Writer::default());
    for w in [&mut new, &mut old] {
        w.0.extend(3i32.to_be_bytes());
    }
    for s in &all {
        s.write(&mut new);
        old.bool(s.disabled).bool(s.disconnected).uuid(&s.uuid).utf(&s.name, 256).bool(false);
    }
    // In either layout, whichever one we expect.
    for (body, expect) in [(&new, 21), (&new, 20), (&old, 21), (&old, 20)] {
        match FromServer::decode_either(channel::PLAYER_STATES, &body.0, expect) {
            Ok(Some(FromServer::PlayerStates(got))) => assert_eq!(got, all, "expecting {expect}"),
            other => panic!("the whole list is lost: {other:?}"),
        }
    }
}

#[test]
fn password_limit_and_completion_edges() {
    let v = server("edges");
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let mut g = FakeGame { players: vec![a, b], ..Default::default() };
    for p in [a, b] {
        v.on_player_logged_in(&mut g, p);
        ask(&v, &mut g, p, ToServer::RequestSecret { compatibility_version: 21 });
    }
    let join = |g: &mut FakeGame, name: &str, pw: Option<&str>| {
        g.sent.clear();
        v.cmd_join(g, Some(b), name, pw);
        g.sent.iter().any(|(to, ch, x)| *to == b && ch == channel::JOINED_GROUP && x[0] == 1)
    };
    ask(&v, &mut g, a, ToServer::CreateGroup { name: "My \"T\" x".into(), password: Some("right".into()), kind: GroupType::Normal });
    assert_eq!(v.group_suggestions("\"My \\\"T"), [r#""My \"T\" x""#]);
    // Clicking a locked group without a password is no guess.
    for _ in 0..20 {
        assert!(!join(&mut g, "My \"T\" x", None));
    }
    assert!(join(&mut g, "My \"T\" x", Some("right")));
    // Rejoining after right passwords never adds up to a block.
    for _ in 0..10 {
        v.cmd_leave(&mut g, Some(b));
        assert!(join(&mut g, "My \"T\" x", Some("right")));
    }
    // A blocked player can still use groups without a password, even when sending one.
    v.cmd_leave(&mut g, Some(b));
    for _ in 0..6 {
        assert!(!join(&mut g, "My \"T\" x", Some("no")));
    }
    v.cmd_leave(&mut g, Some(a));
    ask(&v, &mut g, a, ToServer::CreateGroup { name: "Open".into(), password: None, kind: GroupType::Normal });
    assert!(join(&mut g, "Open", Some("no")));
    v.close();
}

/// Random lists as real servers send them, one player in ten without a name.
#[test]
fn player_lists_read_right_in_either_layout() {
    let (mut wrong, mut lists) = ([0; 4], 0);
    for _ in 0..20_000 {
        let all: Vec<_> = (0..1 + rand_id().as_u128() % 12).map(|_| {
            let id = rand_id();
            let n = id.as_u128() >> 64;
            let name: String = if n % 10 == 0 { String::new() } else { id.simple().to_string().chars().take(3 + (n % 14) as usize).collect() };
            PlayerState { group: (n % 3 == 0).then(rand_id), ..PlayerState::default_disconnected(id, &name) }
        }).collect();
        let (mut new, mut old) = (Writer::default(), Writer::default());
        new.0.extend((all.len() as i32).to_be_bytes());
        old.0.extend((all.len() as i32).to_be_bytes());
        for s in &all {
            s.write(&mut new);
            old.bool(s.disabled).bool(s.disconnected).uuid(&s.uuid).utf(&s.name, 256).bool(s.group.is_some());
            if let Some(g) = &s.group { old.uuid(g); }
        }
        for (i, (body, expect)) in [(&new, 21), (&new, 20), (&old, 21), (&old, 20)].into_iter().enumerate() {
            wrong[i] += !matches!(FromServer::decode_either(channel::PLAYER_STATES, &body.0, expect), Ok(Some(FromServer::PlayerStates(got))) if got == all) as u32;
        }
        lists += 1;
    }
    println!("{lists} lists, misread when: new as new {}, new as old {}, old as new {}, old as old {}", wrong[0], wrong[1], wrong[2], wrong[3]);
    // The expected layout is always right. A guess can only miss on a nameless player, very rarely.
    assert_eq!((wrong[0], wrong[3]), (0, 0));
    assert!(wrong[1] + wrong[2] <= 20, "{wrong:?}");
}

fn rand_id() -> Uuid {
    use std::hash::{BuildHasher, RandomState};
    Uuid::from_u64_pair(RandomState::new().hash_one(0), RandomState::new().hash_one(1))
}

#[test]
fn a_spectator_is_heard_only_when_allowed() {
    for allowed in [false, true] {
        let v = server_with(&format!("spec{allowed}"), &format!("spectator_interaction={allowed}\n"));
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut g = FakeGame { players: vec![a, b], ..Default::default() };
        for p in [a, b] {
            v.on_player_logged_in(&mut g, p);
        }
        let snaps = |spectator| vec![PlayerSnapshot { spectator, ..snap(a) }, snap(b)];
        v.tick(&mut g, snaps(false), 1);
        let [sa, sb] = [a, b].map(|p| {
            ask(&v, &mut g, p, ToServer::RequestSecret { compatibility_version: 21 });
            Session::connect(secret_for(&g, p), ([127, 0, 0, 1], v.port()).into(), mic()).unwrap()
        });
        let t = Instant::now();
        while !(sa.is_connected() && sb.is_connected()) {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut heard = |spectator| {
            v.tick(&mut g, snaps(spectator), 2);
            // Longer than the talking icon's 250 ms, so the last round doesn't count.
            std::thread::sleep(Duration::from_millis(600));
            sb.mixer.lock().unwrap().remove(a);
            for _ in 0..10 {
                sa.mic_sender().send((0..FRAME).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect()).unwrap();
            }
            std::thread::sleep(Duration::from_millis(200));
            sb.is_speaking(a)
        };
        assert_eq!((heard(false), heard(true), heard(false)), (true, allowed, true), "spectator_interaction={allowed}");
        v.close();
    }
}

#[test]
fn leaving_as_the_voice_times_out_does_not_block_the_next_join() {
    let v = server("relog");
    let me = Uuid::from_u128(1);
    let mut g = FakeGame { players: vec![me], ..Default::default() };
    v.on_player_logged_in(&mut g, me);
    v.tick(&mut g, vec![snap(me)], 1);
    ask(&v, &mut g, me, ToServer::RequestSecret { compatibility_version: 21 });
    let s = Session::connect(secret_for(&g, me), ([127, 0, 0, 1], v.port()).into(), mic()).unwrap();
    let t = Instant::now();
    while !s.is_connected() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    v.tick(&mut g, vec![snap(me)], 2);
    drop(s);
    // The server gives up on the voice, and the player leaves before the next tick.
    std::thread::sleep(Duration::from_millis(12_500));
    g.players.clear();
    v.on_player_logged_out(&mut g, me);
    v.tick(&mut g, vec![], 3);
    g.players.push(me);
    v.on_player_logged_in(&mut g, me);
    g.sent.clear();
    ask(&v, &mut g, me, ToServer::RequestSecret { compatibility_version: 21 });
    let _ = secret_for(&g, me);
    v.close();
}

#[test]
fn old_clients_see_a_player_leave() {
    for (version, ch) in [(18, channel::PLAYER_STATE_V18), (20, channel::REMOVE_PLAYER_STATE)] {
        let v = server_with(&format!("leave{version}"), "backwards_compatibility=true\n");
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut g = FakeGame { players: vec![a, b], ..Default::default() };
        for p in [a, b] {
            v.on_player_logged_in(&mut g, p);
        }
        ask(&v, &mut g, a, ToServer::RequestSecret { compatibility_version: version });
        g.sent.clear();
        g.players = vec![a];
        v.on_player_logged_out(&mut g, b);
        let (_, got, body) = g.sent.iter().find(|(to, ..)| *to == a).expect("told");
        assert_eq!(got, ch);
        match FromServer::decode(got, body, version) {
            Ok(Some(FromServer::PlayerState(s))) => assert_eq!((s.uuid, s.name.as_str(), s.disconnected), (b, "P2", true)),
            Ok(Some(FromServer::RemovePlayerState(id))) => assert_eq!(id, b),
            other => panic!("{other:?}"),
        }
        // And they're gone for whoever joins next.
        g.sent.clear();
        g.players.push(Uuid::from_u128(3));
        v.on_player_logged_in(&mut g, Uuid::from_u128(3));
        ask(&v, &mut g, Uuid::from_u128(3), ToServer::RequestSecret { compatibility_version: 21 });
        let all = g.sent.iter().find(|(_, c, _)| c == channel::PLAYER_STATES).unwrap();
        assert!(matches!(FromServer::decode(channel::PLAYER_STATES, &all.2, 21), Ok(Some(FromServer::PlayerStates(l))) if l.len() == 2 && l.iter().all(|s| s.uuid != b)));
        v.close();
    }
}

#[test]
fn a_new_voice_is_never_louder_than_its_volume() {
    let (s, peer) = Peer::new(1000);
    let data = peer.opus(&s);
    let peak = || {
        let mut out = vec![0.0; 2 * FRAME];
        s.mixer.lock().unwrap().fill(&mut out, 2, 48_000);
        out.iter().fold(0f32, |m, v| m.max(v.abs()))
    };
    // The game stutters: a turned-down player's first 200 ms arrive before its next tick.
    for i in 0..10 {
        peer.sound(9, i, &data[i as usize]);
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(s.is_speaking(Uuid::from_u128(9)));
    assert_eq!(peak(), 0.0, "before the tick");
    s.update_positions([0.0; 3], 0.0, 1.0, true, |_| None, |_, _| 0.0);
    assert!((0..3).all(|_| peak() == 0.0), "at 0%");
    s.update_positions([0.0; 3], 0.0, 1.0, true, |_| None, |_, _| 1.0);
    assert!((0..3).any(|_| peak() > 0.05), "at 100%");
}

/// SVC 2.4.x (protocol 17) names no channel in its sound packets: voices were read wrong
/// and came out as noise at full volume (about 0 dB), or not at all.
#[test]
fn a_svc_2_4_server_is_heard() {
    let voice = { let (s, peer) = Peer::new(1000); peer.opus(&s) };
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (me, talker, key) = (Uuid::from_u128(2), Uuid::from_u128(9), Secret::new([7; 16]));
    let init = InitData { secret: [7; 16], connection_id: me, server_port: 0, player_uuid: me, codec: Codec::Voip, mtu_size: 1275, voice_chat_distance: 48.0, keep_alive: 1000, groups_enabled: true, voice_host: String::new(), allow_recording: true, legacy: true, cbc: true, no_channel_ids: true };
    let s = Session::connect(init, socket.local_addr().unwrap(), mic()).unwrap();
    let mut buf = [0; 4096];
    let mut next = || {
        let (n, from) = socket.recv_from(&mut buf).unwrap();
        let r = &mut ByteReader::new(&buf[..n]);
        assert_eq!((r.u8().unwrap(), r.uuid().unwrap()), (MAGIC_BYTE, me));
        (key.decrypt_cbc(&r.byte_array(2048).unwrap()).unwrap(), from)
    };
    let (login, to) = next();
    assert_eq!(login, [&[5][..], me.as_bytes(), &[7; 16]].concat());
    let send = |plain: &[u8]| {
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).byte_array(&key.encrypt_cbc(plain));
        socket.send_to(&w.0, to).unwrap();
    };
    send(&[6]);
    while next().0 != [9] {}
    send(&[10]);
    for (i, data) in voice.iter().take(10).enumerate() {
        // As SVC 2.4's PlayerSoundPacket writes it: sender, data, number, distance, flags.
        let mut w = Writer::default();
        w.u8(2).uuid(&talker).byte_array(data).i64(i as i64).f32(48.0).u8(0);
        send(&w.0);
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(s.is_connected());
    let level = s.audio_level(talker);
    assert!(s.is_speaking(talker) && (-20.0..-3.0).contains(&level), "{level} dB");
}

/// Voice can connect before the server's next tick lists the player: everyone else must still
/// see them connected afterwards.
#[test]
fn connecting_before_the_first_tick_still_shows_as_connected() {
    let v = server("early");
    let me = Uuid::from_u128(1);
    let mut g = FakeGame { players: vec![me], ..Default::default() };
    v.on_player_logged_in(&mut g, me);
    ask(&v, &mut g, me, ToServer::RequestSecret { compatibility_version: 21 });
    let s = Session::connect(secret_for(&g, me), ([127, 0, 0, 1], v.port()).into(), mic()).unwrap();
    let t = Instant::now();
    while !s.is_connected() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    for tick in 1..4 {
        v.tick(&mut g, vec![snap(me)], tick);
    }
    let last = g.sent.iter().rev().find(|(_, ch, _)| ch == channel::PLAYER_STATE).expect("a state");
    assert!(!PlayerState::read(&mut ByteReader::new(&last.2)).unwrap().disconnected);
    v.close();
}

/// A recording hears what you hear: a player turned down to 0% was recorded at full volume until
/// the game's next tick, each time they spoke up after ten quiet seconds.
#[test]
fn a_recording_is_never_louder_than_what_you_hear() {
    use mod_voicechat_client::{mp3::Mp3Decoder, record::Recorder};
    let (s, peer) = Peer::new(1000);
    let data = peer.opus(&s);
    let dir = std::env::temp_dir().join(format!("vc-loud-{}", std::process::id()));
    let r = Recorder::start(&dir, "", 9).unwrap();
    let folder = r.dir.clone();
    *s.shared.recorder.lock().unwrap() = Some(r);
    for i in 0..3 {
        peer.sound(9, i, &data[i as usize]);
    }
    std::thread::sleep(Duration::from_millis(100));
    s.update_positions([0.0; 3], 0.0, 1.0, true, |_| None, |_, _| 0.0);
    for i in 3..10 {
        peer.sound(9, i, &data[i as usize]);
    }
    std::thread::sleep(Duration::from_millis(100));
    let r = s.shared.recorder.lock().unwrap().take().unwrap();
    r.finish().recv().unwrap().unwrap();
    let mut peak = 0f32;
    for f in std::fs::read_dir(&folder).unwrap() {
        let mut dec = Mp3Decoder::new();
        dec.push(&std::fs::read(f.unwrap().path()).unwrap());
        while let Ok(a) = dec.next_frame() {
            peak = a.samples.iter().fold(peak, |m, v| m.max(v.abs()));
        }
    }
    let _ = std::fs::remove_dir_all(dir);
    assert!(peak < 0.01, "a player at 0% was recorded at {peak}");
}
