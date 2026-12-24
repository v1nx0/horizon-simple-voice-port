//! End-to-end against the real server code: two client sessions authenticate over UDP, A's
//! microphone frames are Opus-encoded and routed by the server, and B decodes them into its mixer.

use mod_voicechat_client::audio::FRAME;
use mod_voicechat_client::config::Activation;
use mod_voicechat_client::proto::{COMPATIBILITY_VERSION, InitData, ToServer, channel};
use mod_voicechat_client::voice::{MicSettings, Session};
use voicechat_e2e::config::{ServerConfig, Translations};
use voicechat_e2e::server::{Game, Permission, PlayerSnapshot, Source, Voice};
use voicechat_e2e::text::Component;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Default)]
struct FakeGame {
    players: Vec<Uuid>,
    sent: Vec<(Uuid, String, Vec<u8>)>,
}

impl Game for FakeGame {
    fn online_players(&self) -> Vec<Uuid> {
        self.players.clone()
    }
    fn player_name(&self, p: Uuid) -> Option<String> {
        Some(format!("P{}", p.as_u128()))
    }
    fn display_name(&self, p: Uuid) -> Component {
        Component::literal(&format!("P{}", p.as_u128()))
    }
    fn has_permission(&mut self, _: Uuid, _: Permission) -> bool {
        true
    }
    fn send_payload(&mut self, p: Uuid, ch: &str, body: Vec<u8>) {
        self.sent.push((p, ch.to_owned(), body));
    }
    fn system_message(&mut self, _: Uuid, _: Component) {}
    fn overlay_message(&mut self, _: Uuid, _: Component) {}
    fn kick(&mut self, _: Uuid, _: Component) {}
    fn feedback(&mut self, _: Source, _: Component, _: bool) {}
}

fn snap(id: Uuid, x: f64) -> PlayerSnapshot {
    PlayerSnapshot { uuid: id, name: format!("P{}", id.as_u128()), level: "minecraft:overworld".into(), position: [x, 64.0, 0.0], eye_position: [x, 65.6, 0.0], spectator: false, camera: None }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn spoken_audio_reaches_the_other_client() {
    let dir = std::env::temp_dir().join(format!("svc-client-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("voicechat-server.properties"), "port=0\n").unwrap();
    let server = Voice::start(ServerConfig::load(&dir.join("voicechat-server.properties")), Translations::load(&dir.join("translations.properties")), 25565, "", true).unwrap();
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let mut game = FakeGame { players: vec![a, b], ..Default::default() };
    for p in [a, b] {
        server.on_player_logged_in(&mut game, p);
    }
    server.tick(&mut game, vec![snap(a, 0.0), snap(b, 10.0)], 1);

    let mic = MicSettings { muted: false, disabled: false, activation: Activation::Voice, threshold_db: -50.0, voice_deactivation_delay: 0, ptt_deactivation_delay: 0, gain_db: 0.0, output_buffer: 2, packet_threshold: 3, denoise: false, vad: false, agc: false };
    let connect = |game: &mut FakeGame, me: Uuid| {
        let req = ToServer::RequestSecret { compatibility_version: COMPATIBILITY_VERSION };
        server.on_payload(game, me, req.channel(), &req.encode());
        let body = &game.sent.iter().rev().find(|(p, ch, _)| *p == me && ch == channel::SECRET).expect("secret sent").2;
        let init = InitData::decode(body).unwrap();
        let (host, port) = init.voice_address("127.0.0.1");
        Session::connect(init, format!("{host}:{port}").parse().unwrap(), mic).unwrap()
    };
    let sa = connect(&mut game, a);
    let sb = connect(&mut game, b);
    wait("both connected", || sa.is_connected() && sb.is_connected());
    server.tick(&mut game, vec![snap(a, 0.0), snap(b, 10.0)], 2);

    // A speaks: a 440 Hz tone well above the -50 dB activation threshold.
    let tone: Vec<f32> = (0..FRAME).map(|i| 0.3 * (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin()).collect();
    let mic_a = sa.mic_sender();
    for _ in 0..5 {
        mic_a.send(tone.clone()).unwrap();
    }
    wait("B hearing A", || sb.is_speaking(a));
    // B faces south with A 10 blocks west: A is on its right.
    sb.update_positions([10.0, 65.6, 0.0], 0.0, 1.0, true, |p| (p == a).then_some([0.0, 65.6, 0.0]), |_, _| 1.0);
    wait("two buffered frames", || {
        let mut out = vec![0.0f32; 2 * FRAME];
        sb.mixer.lock().unwrap().fill(&mut out, 2, 48_000);
        let peak = |c: usize| out.iter().skip(c).step_by(2).fold(0f32, |m, v| m.max(v.abs()));
        peak(1) > 0.05 && peak(1) > 2.0 * peak(0)
    });

    sa.close();
    sb.close();
    server.close();
    let _ = std::fs::remove_dir_all(dir);
}
