//! The voice connection (SVC's `ClientVoicechatConnection` and `MicThread`): UDP authentication
//! and connection check, keep-alives, microphone frames encoded and sent, speakers decoded into
//! the mixer with positional gains. Game-independent; `horizon.rs` drives it.

use crate::audio::{FRAME, MIC_TEST, Mixer, RATE};
use crate::agc::Agc;
use crate::config::Activation;
use crate::proto::*;
use crate::secret::Secret;
use rusty_opus::{Application, OpusDecoder, OpusEncoder};
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How the microphone decides to send, from the client config and keys.
#[derive(Clone, Copy, Debug)]
pub struct MicSettings {
    pub muted: bool,
    pub disabled: bool,
    pub activation: Activation,
    pub threshold_db: f64,
    pub voice_deactivation_delay: i32,
    pub ptt_deactivation_delay: i32,
    /// dB, as `microphone_gain`.
    pub gain_db: f64,
    /// SVC's `output_buffer_size` and `audio_packet_threshold`.
    pub output_buffer: usize,
    pub packet_threshold: usize,
    /// SVC's `denoiser` and `voice_activity_detection` (RNNoise's speech detection).
    pub denoise: bool,
    pub vad: bool,
    /// SVC's `automatic_gain_control`: replaces `gain_db` when on.
    pub agc: bool,
}

impl MicSettings {
    /// Whether RNNoise has work: the denoiser, or speech detection for voice activation.
    fn needs_rnnoise(&self) -> bool {
        self.denoise || self.agc || (self.vad && self.activation == Activation::Voice)
    }

    /// SVC's `MicrophoneProcessor.preprocess` after the denoiser: automatic gain, or the fixed gain.
    fn gain(&self, agc: &mut Agc, mut frame: Vec<f32>, speech: f32, ptt: bool) -> Vec<f32> {
        if self.agc && frame.len() == FRAME {
            // SVC raises the gain only on clear speech the user is sending (`shouldAdjustGain`).
            let raise = speech >= 0.95 && (ptt || self.activation == Activation::Voice);
            agc.process(&mut frame, speech, if raise { 12.0 } else { 0.0 });
            frame
        } else {
            amplify(frame, self.gain_db)
        }
    }
}


/// State the game thread, the network thread and the microphone thread share.
pub struct Shared {
    pub closed: AtomicBool,
    pub authenticated: AtomicBool,
    pub connected: AtomicBool,
    pub ptt: AtomicBool,
    pub whisper: AtomicBool,
    /// The microphone is sending right now (the HUD's talking icon).
    pub talking: AtomicBool,
    /// What's being sent is a whisper, held through the release delay (the HUD's whisper icon).
    pub whispering: AtomicBool,
    /// The last microphone frame's level, 0 to 1 on SVC's dB scale (`f32` bits): the settings meter.
    pub level: AtomicU32,
    /// Play the microphone back instead of sending it (the settings' mic test).
    pub mic_test: AtomicBool,
    last_keep_alive: AtomicU64,
    pub mic: Mutex<MicSettings>,
    /// The recording session, while one runs: what we send and what we hear goes into it.
    pub recorder: Mutex<Option<crate::record::Recorder>>,
    start: Instant,
}

impl Shared {
    fn new(mic: MicSettings) -> Self {
        Self {
            closed: AtomicBool::new(false),
            authenticated: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            ptt: AtomicBool::new(false),
            whisper: AtomicBool::new(false),
            talking: AtomicBool::new(false),
            whispering: AtomicBool::new(false),
            level: AtomicU32::new(0),
            mic_test: AtomicBool::new(false),
            last_keep_alive: AtomicU64::new(0),
            mic: Mutex::new(mic),
            recorder: Mutex::new(None),
            start: Instant::now(),
        }
    }

    /// Whether this frame would be sent (SVC's `shouldTransmitAudio`), counting the hold after
    /// speech or push to talk ends in frames.
    /// `testing`: the mic test, which SVC's PTTMicrophoneProcessor plays back without the key.
    fn transmits(&self, m: &MicSettings, frame: &[f32], speech: f32, testing: bool, hold: &mut i32) -> bool {
        let (active, delay) = match m.activation {
            Activation::Ptt => (testing || self.ptt.load(Relaxed) || self.whisper.load(Relaxed), m.ptt_deactivation_delay),
            // SVC's whisper activator: the whisper key sends in voice activation too.
            Activation::Voice if self.whisper.load(Relaxed) => (true, m.ptt_deactivation_delay),
            // SVC's VoiceMicrophoneProcessor: RNNoise's speech probability, or the level threshold.
            Activation::Voice if m.vad => (speech >= 0.5, m.voice_deactivation_delay),
            Activation::Voice => (level_db(frame) >= m.threshold_db, m.voice_deactivation_delay),
        };
        if active {
            *hold = delay as i32;
        } else if *hold > 0 {
            *hold -= 1;
        } else {
            return false;
        }
        true
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Where {
    /// At this player (a proximity `PlayerSound`).
    Player(Uuid),
    /// At a fixed point (`LocationSound`).
    At([f64; 3]),
    /// Everywhere at full volume (`GroupSound`).
    Group,
}

struct Speaker {
    decoder: OpusDecoder,
    last_seq: i64,
    at: Where,
    distance: f32,
    heard: Instant,
    /// The last frame's level in dB (SVC's `TalkCache` audio level).
    level: f64,
    /// The plugin category the last packet named.
    category: Option<String>,
    /// The last packet was whispered (SVC's `TalkCache.isWhispering`).
    whispering: bool,
    /// Packets that came ahead of a missing one, held for it (SVC's `audio_packet_threshold`).
    early: std::collections::BTreeMap<i64, Vec<u8>>,
}

pub struct Session {
    pub init: InitData,
    pub shared: Arc<Shared>,
    pub mixer: Arc<Mutex<Mixer>>,
    socket: Arc<UdpSocket>,
    secret: Arc<Secret>,
    speakers: Arc<Mutex<HashMap<Uuid, Speaker>>>,
    mic_tx: SyncSender<Vec<f32>>,
}

fn application(codec: Codec) -> Application {
    match codec {
        Codec::Voip => Application::Voip,
        Codec::Audio => Application::Audio,
        Codec::RestrictedLowdelay => Application::RestrictedLowDelay,
    }
}

/// Left and right gain for a source at `src` heard from `listener` facing `yaw` (Minecraft
/// degrees: 0 faces +Z): OpenAL's linear distance model up to `max` (SVC's), panned by side.
/// `pan` false is SVC's audio type OFF: distance only, the same on both sides.
pub fn spatial_gain(listener: [f64; 3], yaw: f32, src: [f64; 3], max: f32, pan: bool) -> [f32; 2] {
    let d = [src[0] - listener[0], src[1] - listener[1], src[2] - listener[2]];
    let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    // A server can send a NaN or infinite position, or a distance of 0: silence, never NaN audio.
    let att = (1.0 - dist / max as f64).clamp(0.0, 1.0) as f32;
    if !att.is_finite() {
        return [0.0; 2];
    }
    let yaw = (yaw as f64).to_radians();
    let pan = if pan && dist > 1e-3 { ((d[0] * -yaw.cos() + d[2] * -yaw.sin()) / dist) as f32 } else { 0.0 };
    let side = |p: f32| (((1.0 + p) * 0.5).sqrt() * std::f32::consts::SQRT_2).min(1.0) * att;
    [side(-pan), side(pan)]
}

impl Session {
    /// Opens the UDP socket and starts the network and microphone threads.
    pub fn connect(init: InitData, addr: SocketAddr, mic: MicSettings) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        socket.connect(addr)?;
        socket.set_read_timeout(Some(Duration::from_millis(250)))?;
        let shared = Arc::new(Shared::new(mic));
        let (mic_tx, mic_rx) = mpsc::sync_channel(8);
        let s = Self {
            secret: Arc::new(Secret::new(init.secret)),
            init,
            shared,
            mixer: Arc::default(),
            socket: Arc::new(socket),
            speakers: Arc::default(),
            mic_tx,
        };
        let net = s.handle();
        std::thread::Builder::new().name("VoiceChatConnectionThread".into()).spawn(move || net.run_network())?;
        let mic_side = s.handle();
        std::thread::Builder::new().name("VoiceChatMicrophoneThread".into()).spawn(move || mic_side.run_microphone(mic_rx))?;
        Ok(s)
    }

    fn handle(&self) -> Handle {
        Handle {
            init: self.init.clone(),
            shared: self.shared.clone(),
            mixer: self.mixer.clone(),
            socket: self.socket.clone(),
            secret: self.secret.clone(),
            speakers: self.speakers.clone(),
        }
    }

    /// Where the audio thread sends microphone frames.
    pub fn mic_sender(&self) -> SyncSender<Vec<f32>> {
        self.mic_tx.clone()
    }

    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Relaxed)
    }

    /// No keep-alive for ten intervals (SVC's `checkTimeout`).
    pub fn timed_out(&self) -> bool {
        self.is_connected() && self.shared.now().saturating_sub(self.shared.last_keep_alive.load(Relaxed)) > self.init.keep_alive.max(1) as u64 * 10
    }

    /// Recomputes every speaker's gains from the listener and forgets silent ones.
    /// `channel_volume` is the per-player (or other sounds') multiplier from the volumes screen.
    pub fn update_positions(&self, listener: [f64; 3], yaw: f32, volume: f32, pan: bool, mut player_at: impl FnMut(Uuid) -> Option<[f64; 3]>, channel_volume: impl Fn(Uuid, Option<&str>) -> f32) {
        // Speakers before mixer, as `on_sound` does: the other order froze the game for good.
        let mut speakers = self.speakers.lock().unwrap_or_else(|e| e.into_inner());
        let mut mixer = self.mixer.lock().unwrap_or_else(|e| e.into_inner());
        speakers.retain(|id, sp| {
            if sp.heard.elapsed() > Duration::from_secs(10) {
                mixer.remove(*id);
                return false;
            }
            let src = match sp.at {
                // SVC drops audio from a player it can't find, but our lookup misses players
                // that are there (Donut SMP), so play them unpanned instead.
                Where::Player(p) => player_at(p),
                Where::At(p) => Some(p),
                Where::Group => None,
            };
            // A group voice plays unpanned at full volume.
            let g = src.map_or([1.0; 2], |p| spatial_gain(listener, yaw, p, sp.distance, pan));
            let v = volume * channel_volume(*id, sp.category.as_deref());
            mixer.set_gain(*id, g.map(|g| g * v));
            true
        });
    }

    /// A channel's level in dB while it talks, -127 after 250 ms of silence (SVC's
    /// `TalkCache.getPlayerAudioLevel`): the volume sliders' meter.
    pub fn audio_level(&self, channel: Uuid) -> f64 {
        let speakers = self.speakers.lock().unwrap_or_else(|e| e.into_inner());
        speakers.get(&channel).filter(|s| s.heard.elapsed() < Duration::from_millis(250)).map_or(-127.0, |s| s.level)
    }

    /// A category's level (SVC's `getCategoryAudioLevel`): the loudest channel in it now. A
    /// channel without a category that isn't a player's counts as `other`.
    pub fn category_level(&self, category: &str, is_player: impl Fn(Uuid) -> bool) -> f64 {
        let speakers = self.speakers.lock().unwrap_or_else(|e| e.into_inner());
        speakers
            .iter()
            .filter(|(id, s)| s.heard.elapsed() < Duration::from_millis(250) && s.category.as_deref().or((!is_player(**id)).then_some("other")) == Some(category))
            .map(|(_, s)| s.level)
            .fold(-127.0, f64::max)
    }

    /// Stops a channel (SVC's `closeAudioChannel`, when its player disconnects).
    pub fn close_channel(&self, id: Uuid) {
        self.speakers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        self.mixer.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// Whether `sender` is audible now (the speaking indicators).
    pub fn is_speaking(&self, channel: Uuid) -> bool {
        self.mixer.lock().unwrap_or_else(|e| e.into_inner()).active(channel)
    }

    /// SVC's debug overlay: each audio channel with the packets it holds back for a missing one.
    pub fn channel_debug(&self) -> Vec<(Uuid, usize)> {
        self.speakers.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(id, s)| (*id, s.early.len())).collect()
    }

    /// Whether `channel` is speaking now in a whisper.
    pub fn is_whispering(&self, channel: Uuid) -> bool {
        self.is_speaking(channel) && self.speakers.lock().unwrap_or_else(|e| e.into_inner()).get(&channel).is_some_and(|s| s.whispering)
    }

    pub fn close(&self) {
        self.shared.closed.store(true, Relaxed);
        self.mixer.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// What the background threads hold.
struct Handle {
    init: InitData,
    shared: Arc<Shared>,
    mixer: Arc<Mutex<Mixer>>,
    socket: Arc<UdpSocket>,
    secret: Arc<Secret>,
    speakers: Arc<Mutex<HashMap<Uuid, Speaker>>>,
}

impl Handle {
    fn send(&self, p: &VoicePacket) {
        self.send_plain(&p.encode());
    }

    fn send_plain(&self, plain: &[u8]) {
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).uuid(&self.init.connection_id).byte_array(&if self.init.cbc { self.secret.encrypt_cbc(plain) } else { self.secret.encrypt(plain) });
        if let Err(e) = self.socket.send(&w.0) {
            log::debug!(logger: crate::horizon::OWN_LOG, "Voice packet not sent: {e}");
        }
    }

    fn run_network(self) {
        let sh = &self.shared;
        let mut nonce = None;
        let mut last_try: Option<Instant> = None;
        let mut buf = vec![0u8; 4096];
        while !sh.closed.load(Relaxed) {
            if !sh.connected.load(Relaxed) && last_try.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                last_try = Some(Instant::now());
                match nonce {
                    // Protocols 17 to 20 (SVC 2.4.x to 2.6.x): authentication carries the player and the secret,
                    // and the connection check has no nonce.
                    None if self.init.legacy => {
                        let mut w = Writer::default();
                        w.u8(0x5).uuid(&self.init.player_uuid).raw(&self.init.secret);
                        self.send_plain(&w.0);
                    }
                    Some(_) if self.init.legacy => self.send_plain(&[0x9]),
                    None => self.send(&VoicePacket::Authenticate),
                    Some(nonce) => self.send(&VoicePacket::ConnectionCheck { nonce }),
                }
            }
            let Ok(n) = self.socket.recv(&mut buf) else { continue };
            let r = &mut ByteReader::new(&buf[..n]);
            if r.u8() != Ok(MAGIC_BYTE) {
                continue;
            }
            let Some(packet) = r.byte_array(MAX_VOICE_CHAT_PACKET_SIZE).ok().and_then(|b| if self.init.cbc { self.secret.decrypt_cbc(&b) } else { self.secret.decrypt(&b) }).and_then(|p| if self.init.no_channel_ids { VoicePacket::decode_v17(&p) } else { VoicePacket::decode(&p) }.ok()) else {
                continue;
            };
            match packet {
                VoicePacket::AuthenticateAck { nonce: n } if nonce.is_none() => {
                    log::info!(logger: crate::horizon::OWN_LOG, "Voice server accepted authentication");
                    nonce = Some(n);
                    sh.authenticated.store(true, Relaxed);
                    last_try = None;
                }
                VoicePacket::ConnectionCheckAck if nonce.is_some() && !sh.connected.load(Relaxed) => {
                    log::info!(logger: crate::horizon::OWN_LOG, "Voice connection established");
                    sh.last_keep_alive.store(sh.now(), Relaxed);
                    sh.connected.store(true, Relaxed);
                }
                VoicePacket::KeepAlive => {
                    sh.last_keep_alive.store(sh.now(), Relaxed);
                    self.send(&VoicePacket::KeepAlive);
                }
                p @ VoicePacket::Ping { .. } => self.send(&p),
                VoicePacket::PlayerSound { channel_id, sender, data, sequence_number, distance, category, whispering } => {
                    self.on_sound(channel_id, Where::Player(sender), &data, sequence_number, distance, category, whispering)
                }
                VoicePacket::LocationSound { channel_id, location, data, sequence_number, distance, category, .. } => {
                    self.on_sound(channel_id, Where::At(location), &data, sequence_number, distance, category, false)
                }
                VoicePacket::GroupSound { channel_id, data, sequence_number, category, .. } => {
                    self.on_sound(channel_id, Where::Group, &data, sequence_number, 0.0, category, false)
                }
                _ => {}
            }
        }
    }

    fn on_sound(&self, channel: Uuid, at: Where, data: &[u8], seq: i64, distance: f32, category: Option<String>, whispering: bool) {
        let mic = *self.shared.mic.lock().unwrap_or_else(|e| e.into_inner());
        if mic.disabled {
            return;
        }
        let mut speakers = self.speakers.lock().unwrap_or_else(|e| e.into_inner());
        let sp = match speakers.entry(channel) {
            std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                let Ok(decoder) = OpusDecoder::new(RATE as i32, 1) else { return };
                v.insert(Speaker { decoder, last_seq: -1, at, distance, heard: Instant::now(), level: -127.0, category: None, whispering, early: Default::default() })
            }
        };
        (sp.at, sp.distance, sp.heard, sp.category, sp.whispering) = (at, distance, Instant::now(), category, whispering);
        let mut mixer = self.mixer.lock().unwrap_or_else(|e| e.into_inner());
        mixer.start_frames = mic.output_buffer.max(1);
        mixer.wait_for_gain(channel);
        // An empty packet ends a sentence: what still waits for a missing packet plays first
        // (SVC's AudioPacketBuffer flush), then the next packet starts a fresh stream.
        let end = data.is_empty();
        let packets = if end { std::mem::take(&mut sp.early).into_iter().collect() } else { reorder(&mut sp.early, &mut sp.last_seq, seq, data, mic.packet_threshold) };
        for (seq, data) in packets {
            let mut pcm = vec![0f32; FRAME];
            if data.is_empty() {
                // A lost frame, given up on: conceal it.
                if sp.decoder.decode(&[], FRAME, &mut pcm).is_ok() {
                    mixer.push(channel, &pcm);
                    self.record(&mixer, channel, &pcm);
                }
                continue;
            }
            match sp.decoder.decode(&data, FRAME, &mut pcm) {
                Ok(n) => {
                    sp.level = level_db(&pcm[..n.min(FRAME)]);
                    mixer.push(channel, &pcm[..n.min(FRAME)]);
                    self.record(&mixer, channel, &pcm[..n.min(FRAME)]);
                }
                Err(e) => log::debug!(logger: crate::horizon::OWN_LOG, "Undecodable voice packet {seq}: {e:?}"),
            }
        }
        if end {
            if let Ok(d) = OpusDecoder::new(RATE as i32, 1) {
                sp.decoder = d;
            }
            sp.last_seq = -1;
        }
    }

    fn record(&self, mixer: &Mixer, channel: Uuid, pcm: &[f32]) {
        if let Some(r) = self.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            r.stereo(channel, pcm, mixer.gain(channel));
        }
    }

    fn run_microphone(self, frames: Receiver<Vec<f32>>) {
        let sh = &self.shared;
        let new_encoder = || OpusEncoder::new(RATE as i32, 1, application(self.init.codec));
        let Ok(mut encoder) = new_encoder() else {
            log::error!(logger: crate::horizon::OWN_LOG, "Opus encoder unavailable");
            return;
        };
        let mut out = vec![0u8; (self.init.mtu_size.max(64) as usize).min(MAX_OPUS_PAYLOAD_SIZE)];
        let mut seq: i64 = 0;
        let mut hold = 0;
        let mut sending = false;
        let mut whisper_latch = false;
        let stop = |sending: &mut bool, encoder: &mut OpusEncoder, seq: &mut i64| {
            if std::mem::take(sending) {
                self.send(&VoicePacket::Mic { data: Vec::new(), sequence_number: *seq, whispering: false });
                *seq += 1;
                if let Ok(e) = new_encoder() {
                    *encoder = e;
                }
            }
            sh.talking.store(false, Relaxed);
            sh.whispering.store(false, Relaxed);
        };
        let mut denoiser = Denoiser::new();
        let mut agc = Agc::new(FRAME, RATE);
        while !sh.closed.load(Relaxed) {
            let frame = match frames.recv_timeout(Duration::from_millis(100)) {
                Ok(f) => f,
                Err(RecvTimeoutError::Timeout) => {
                    stop(&mut sending, &mut encoder, &mut seq);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let m = *sh.mic.lock().unwrap_or_else(|e| e.into_inner());
            // RNNoise only for frames that can be heard: not while muted, off or disconnected.
            let live = sh.mic_test.load(Relaxed) || !(m.muted || m.disabled || !sh.connected.load(Relaxed));
            let (frame, speech) = if live && m.needs_rnnoise() { denoiser.process(frame, m.denoise) } else { (frame, 0.0) };
            let frame = m.gain(&mut agc, frame, speech, sh.ptt.load(Relaxed));
            sh.level.store((((level_db(&frame) + 127.0) / 127.0) as f32).to_bits(), Relaxed);
            if sh.mic_test.load(Relaxed) {
                // SVC plays back only what would be sent.
                if sh.transmits(&m, &frame, speech, true, &mut hold) {
                    self.mixer.lock().unwrap_or_else(|e| e.into_inner()).push(MIC_TEST, &frame);
                }
                stop(&mut sending, &mut encoder, &mut seq);
                continue;
            }
            if m.muted || m.disabled || !sh.connected.load(Relaxed) {
                hold = 0;
                stop(&mut sending, &mut encoder, &mut seq);
                continue;
            }
            // SVC latches the whisper through the release delay; a plain push to talk ends it.
            let key_whisper = sh.whisper.load(Relaxed);
            if key_whisper {
                whisper_latch = true;
            } else if sh.ptt.load(Relaxed) {
                whisper_latch = false;
            }
            if !sh.transmits(&m, &frame, speech, false, &mut hold) {
                whisper_latch = false;
                sh.whispering.store(false, Relaxed);
                stop(&mut sending, &mut encoder, &mut seq);
                continue;
            }
            let whisper = whisper_latch;
            sh.whispering.store(whisper, Relaxed);
            match encoder.encode(&frame, FRAME, &mut out) {
                Ok(n) => {
                    if !sending {
                        log::info!(logger: crate::horizon::OWN_LOG, "Sending voice{}", if whisper { " (whisper)" } else { "" });
                    }
                    self.send(&VoicePacket::Mic { data: out[..n].to_vec(), sequence_number: seq, whispering: whisper });
                    if let Some(r) = sh.recorder.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        r.mono(self.init.player_uuid, &frame);
                    }
                    seq += 1;
                    sending = true;
                    sh.talking.store(true, Relaxed);
                }
                Err(e) => log::warn!(logger: crate::horizon::OWN_LOG, "Opus encoding failed: {e:?}"),
            }
        }
        sh.talking.store(false, Relaxed);
    }
}

/// SVC's mic test with no voice connection: its own microphone thread playing back, through
/// its own speaker, what would be sent.
pub struct MicTest {
    pub shared: Arc<Shared>,
    pub mixer: Arc<Mutex<Mixer>>,
    tx: SyncSender<Vec<f32>>,
}

impl MicTest {
    pub fn start(mic: MicSettings) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::new(mic));
        shared.mic_test.store(true, Relaxed);
        let mixer: Arc<Mutex<Mixer>> = Arc::default();
        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(8);
        let (sh, mx) = (shared.clone(), mixer.clone());
        std::thread::Builder::new().name("VoiceTestingThread".into()).spawn(move || {
            let mut hold = 0;
            let mut denoiser = Denoiser::new();
            let mut agc = Agc::new(FRAME, RATE);
            while !sh.closed.load(Relaxed) {
                let Ok(frame) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
                let m = *sh.mic.lock().unwrap_or_else(|e| e.into_inner());
                let (frame, speech) = if m.needs_rnnoise() { denoiser.process(frame, m.denoise) } else { (frame, 0.0) };
                // SVC's PTT processor counts the mic test as transmitting for the gain.
                let frame = m.gain(&mut agc, frame, speech, true);
                sh.level.store((((level_db(&frame) + 127.0) / 127.0) as f32).to_bits(), Relaxed);
                if sh.transmits(&m, &frame, speech, true, &mut hold) {
                    mx.lock().unwrap_or_else(|e| e.into_inner()).push(MIC_TEST, &frame);
                }
            }
        })?;
        Ok(Self { shared, mixer, tx })
    }

    pub fn mic_sender(&self) -> SyncSender<Vec<f32>> {
        self.tx.clone()
    }
}

impl Drop for MicTest {
    fn drop(&mut self) {
        self.shared.closed.store(true, Relaxed);
    }
}

/// SVC's RNNoise step (`MicrophoneProcessor.preprocess`): the speech probability of every
/// frame, and the noise taken out when the denoiser is on. nnnoiseless is RNNoise in Rust.
struct Denoiser(Box<nnnoiseless::DenoiseState<'static>>);

impl Denoiser {
    fn new() -> Self {
        Self(nnnoiseless::DenoiseState::new())
    }

    fn process(&mut self, mut frame: Vec<f32>, denoise: bool) -> (Vec<f32>, f32) {
        const N: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
        let mut speech = 0f32;
        let (mut input, mut output) = ([0f32; N], [0f32; N]);
        for chunk in frame.chunks_mut(N).filter(|c| c.len() == N) {
            // RNNoise works on 16-bit sample values.
            input.iter_mut().zip(chunk.iter()).for_each(|(i, s)| *i = s * 32768.0);
            speech = speech.max(self.0.process_frame(&mut output, &input));
            if denoise {
                chunk.iter_mut().zip(output.iter()).for_each(|(s, o)| *s = (o / 32768.0).clamp(-1.0, 1.0));
            }
        }
        (frame, speech)
    }
}

/// `microphone_gain` applied, held below clipping (SVC's `VolumeManager.adjustVolume`, without
/// its smoothing over frames). -40 dB and under is silence.
fn amplify(mut frame: Vec<f32>, gain_db: f64) -> Vec<f32> {
    let peak = frame.iter().fold(0f32, |m, s| m.max(s.abs()));
    let mut mul = if gain_db <= -40.0 { 0.0 } else { 10f32.powf(gain_db as f32 / 20.0) };
    if peak > 0.0 {
        mul = mul.min(1.0 / peak);
    }
    frame.iter_mut().for_each(|s| *s *= mul);
    frame
}

/// The frame's peak in dB (SVC's `AudioUtils.getHighestAudioLevel`): 0 is full scale.
pub fn level_db(frame: &[f32]) -> f64 {
    let peak = frame.iter().fold(0f32, |m, s| m.max(s.abs())) as f64;
    if peak <= 0.0 { -127.0 } else { (20.0 * peak.log10()).max(-127.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_positions_and_distances_are_silent() {
        let at = [0.0, 64.0, 0.0];
        assert_eq!(spatial_gain(at, 0.0, [f64::NAN, 64.0, 0.0], 48.0, true), [0.0; 2]);
        assert_eq!(spatial_gain(at, 0.0, at, 0.0, true), [0.0; 2]);
        assert_eq!(spatial_gain(at, 0.0, [f64::INFINITY, 64.0, 0.0], 48.0, false), [0.0; 2]);
    }

    #[test]
    fn gains_pan_by_side_and_fade_with_distance() {
        let at = [0.0, 64.0, 0.0];
        // Facing +Z (south), west (-X) is to the right.
        let [l, r] = spatial_gain(at, 0.0, [-5.0, 64.0, 0.0], 48.0, true);
        assert!(r > 0.85 && l < 0.1, "{l} {r}");
        let [l, r] = spatial_gain(at, 0.0, [0.0, 64.0, 24.0], 48.0, true);
        assert!((l - r).abs() < 1e-5 && (l - 0.5).abs() < 1e-5, "{l} {r}");
        // Facing west (yaw 90), north (-Z) is to the right.
        let [l, r] = spatial_gain(at, 90.0, [0.0, 64.0, -5.0], 48.0, true);
        assert!(r > l);
        assert_eq!(spatial_gain(at, 0.0, [0.0, 64.0, 60.0], 48.0, true), [0.0, 0.0]);
    }

    #[test]
    fn audio_type_off_and_mic_gain() {
        let [l, r] = spatial_gain([0.0; 3], 0.0, [-24.0, 0.0, 0.0], 48.0, false);
        assert!((l - 0.5).abs() < 1e-5 && (r - 0.5).abs() < 1e-5, "{l} {r}");
        assert_eq!(amplify(vec![0.1, -0.2], 0.0), vec![0.1, -0.2]);
        assert_eq!(amplify(vec![0.5], -40.0), vec![0.0]);
        // +20 dB on a 0.5 peak would clip: held at full scale instead.
        assert_eq!(amplify(vec![0.5, -0.25], 20.0), vec![1.0, -0.5]);
    }

    #[test]
    fn level_is_peak_db() {
        assert_eq!(level_db(&[0.0; 4]), -127.0);
        assert!((level_db(&[0.1, -1.0]) - 0.0).abs() < 1e-9);
        assert!((level_db(&[0.01]) + 40.0).abs() < 1e-6);
    }
}

/// SVC's out-of-order handling: packets in sequence order, ready to play. A packet ahead of a
/// missing one waits in `early` until the gap fills or more than `threshold` wait; then the
/// gap is given up as lost (an empty packet each, at most three, to conceal) and play goes on.
/// A packet older than the last played is dropped.
fn reorder(early: &mut std::collections::BTreeMap<i64, Vec<u8>>, last: &mut i64, seq: i64, data: &[u8], threshold: usize) -> Vec<(i64, Vec<u8>)> {
    if *last >= 0 && seq <= *last {
        return Vec::new();
    }
    early.insert(seq, data.to_vec());
    let mut out = Vec::new();
    while let Some((&next, _)) = early.first_key_value() {
        if *last >= 0 && next != *last + 1 {
            if early.len() <= threshold {
                break;
            }
            out.extend(((next - 3).max(*last + 1)..next).map(|s| (s, Vec::new())));
        }
        let (s, d) = early.pop_first().unwrap();
        out.push((s, d));
        *last = s;
    }
    out
}

#[cfg(test)]
mod reorder_tests {
    #[test]
    fn late_packets_are_waited_for_then_given_up() {
        let (mut early, mut last) = (Default::default(), -1);
        let seqs = |v: Vec<(i64, Vec<u8>)>| v.into_iter().map(|(s, d)| (s, d.is_empty())).collect::<Vec<_>>();
        assert_eq!(seqs(super::reorder(&mut early, &mut last, 0, &[1], 2)), [(0, false)]);
        assert!(super::reorder(&mut early, &mut last, 2, &[1], 2).is_empty(), "1 is missing: wait");
        assert_eq!(seqs(super::reorder(&mut early, &mut last, 1, &[1], 2)), [(1, false), (2, false)]);
        assert!(super::reorder(&mut early, &mut last, 1, &[1], 2).is_empty(), "too late");
        assert!(super::reorder(&mut early, &mut last, 4, &[1], 2).is_empty());
        assert!(super::reorder(&mut early, &mut last, 5, &[1], 2).is_empty());
        assert_eq!(seqs(super::reorder(&mut early, &mut last, 6, &[1], 2)), [(3, true), (4, false), (5, false), (6, false)]);
        // Threshold 0 plays at once, concealing the gap.
        assert_eq!(seqs(super::reorder(&mut early, &mut last, 8, &[1], 0)), [(7, true), (8, false)]);
    }
}

#[cfg(test)]
mod denoiser_tests {

    #[test]
    fn silence_is_not_speech_and_noise_is_reduced() {
        let mut d = super::Denoiser::new();
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 0.02 - 0.01
        };
        let (mut before, mut after, mut speech) = (0f32, 0f32, 0f32);
        for i in 0..200 {
            let frame: Vec<f32> = (0..super::FRAME).map(|_| noise()).collect();
            let energy = frame.iter().map(|s| s * s).sum::<f32>();
            let (out, p) = d.process(frame, true);
            assert_eq!(out.len(), super::FRAME);
            // Measured after RNNoise has learned the noise.
            if i >= 100 {
                before += energy;
                after += out.iter().map(|s| s * s).sum::<f32>();
            }
            speech = speech.max(p);
        }
        assert!(speech < 0.5, "white noise read as speech: {speech}");
        assert!(after < before * 0.8, "noise kept: {before} -> {after}");
    }
}

#[cfg(test)]
mod mic_test_tests {
    use super::*;

    #[test]
    fn mic_test_plays_back_without_the_push_to_talk_key() {
        let m = MicSettings { muted: false, disabled: false, activation: Activation::Ptt, threshold_db: -50.0, voice_deactivation_delay: 0, ptt_deactivation_delay: 0, gain_db: 0.0, output_buffer: 2, packet_threshold: 3, denoise: false, vad: false, agc: false };
        let sh = Shared::new(m);
        let mut hold = 0;
        assert!(sh.transmits(&m, &[0.0; FRAME], 0.0, true, &mut hold));
        assert!(!sh.transmits(&m, &[0.0; FRAME], 0.0, false, &mut hold), "talking still needs the key");
    }
}

