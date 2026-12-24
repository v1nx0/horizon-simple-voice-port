//! Sound in and out through cpal: the microphone as 20 ms frames of 48 kHz mono, and a mixer
//! that plays every speaker's decoded voice with its own left/right gain.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use uuid::Uuid;

pub const RATE: u32 = 48_000;
/// 20 ms at 48 kHz, SVC's `AudioUtils.FRAME_SIZE`.
pub const FRAME: usize = 960;
/// Frames a speaker buffers before it starts playing, to ride out network jitter.
const START_FRAMES: usize = 2;
/// The most a speaker may lag behind; older audio is dropped.
const MAX_FRAMES: usize = 10;

/// Streaming linear resampler: feed samples at one rate, get them at another.
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
    cur: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { step: from as f64 / to as f64, pos: 0.0, prev: 0.0, cur: 0.0 }
    }
    /// Feeds one input sample and emits every output sample now due.
    pub fn push(&mut self, s: f32, mut out: impl FnMut(f32)) {
        self.prev = self.cur;
        self.cur = s;
        while self.pos < 1.0 {
            out(self.prev + (self.cur - self.prev) * self.pos as f32);
            self.pos += self.step;
        }
        self.pos -= 1.0;
    }
}

struct Source {
    buf: VecDeque<f32>,
    gain: [f32; 2],
    playing: bool,
    /// Its volume is known. A player's voice waits for the game's next tick to say so: before
    /// that it would play at full volume, however far away or turned down the player is.
    placed: bool,
    /// When audio last arrived: SVC's TalkCache counts a voice as talking for 250 ms after.
    pushed: Option<std::time::Instant>,
}

/// Every speaker's pending audio, mixed to stereo at 48 kHz and pulled at the device's rate.
pub struct Mixer {
    /// SVC's `output_buffer_size`: frames a voice gathers before it starts playing.
    pub start_frames: usize,
    sources: HashMap<Uuid, Source>,
    pos: f64,
    prev: [f32; 2],
    cur: [f32; 2],
}

impl Default for Mixer {
    fn default() -> Self {
        Self { start_frames: START_FRAMES, sources: HashMap::new(), pos: 0.0, prev: [0.0; 2], cur: [0.0; 2] }
    }
}

impl Mixer {
    /// Queues decoded 48 kHz mono samples for `id`.
    pub fn push(&mut self, id: Uuid, pcm: &[f32]) {
        let s = self.sources.entry(id).or_insert_with(|| Source { buf: VecDeque::new(), gain: [1.0; 2], playing: false, placed: true, pushed: None });
        s.buf.extend(pcm);
        s.pushed = Some(std::time::Instant::now());
        let over = s.buf.len().saturating_sub(MAX_FRAMES.max(2 * self.start_frames) * FRAME);
        s.buf.drain(..over);
    }
    pub fn set_gain(&mut self, id: Uuid, gain: [f32; 2]) {
        if let Some(s) = self.sources.get_mut(&id) {
            s.gain = gain;
            s.placed = true;
        }
    }
    /// A voice new to the mixer stays silent until its first `set_gain`.
    pub fn wait_for_gain(&mut self, id: Uuid) {
        self.sources.entry(id).or_insert_with(|| Source { buf: VecDeque::new(), gain: [1.0; 2], playing: false, placed: false, pushed: None });
    }
    /// A voice's current stereo gain (what a recording of it should hear).
    /// shortcut: silent until the first `set_gain`, so a recording misses a new voice's first tick
    /// (50 ms); hold those frames back if anyone hears it.
    pub fn gain(&self, id: Uuid) -> [f32; 2] {
        self.sources.get(&id).map_or([1.0; 2], |s| if s.placed { s.gain } else { [0.0; 2] })
    }
    /// Queues a whole sound at once, past the voice buffer's cap (the speaker test).
    pub fn play(&mut self, id: Uuid, pcm: &[f32]) {
        self.sources.entry(id).or_insert_with(|| Source { buf: VecDeque::new(), gain: [1.0; 2], playing: false, placed: true, pushed: None }).buf.extend(pcm);
    }
    pub fn remove(&mut self, id: Uuid) {
        self.sources.remove(&id);
    }
    /// Silences every voice; the speaker and mic tests keep playing (they run while voice chat is off).
    pub fn clear(&mut self) {
        self.sources.retain(|id, _| *id == TEST_SOUND || *id == MIC_TEST);
    }
    /// Whether `id` has audio waiting or playing, or had some in the last 250 ms (so the
    /// talking ring doesn't flicker between packets).
    pub fn active(&self, id: Uuid) -> bool {
        self.sources.get(&id).is_some_and(|s| !s.buf.is_empty() || s.pushed.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250)))
    }

    fn next_frame(&mut self) -> [f32; 2] {
        let mut out = [0.0f32; 2];
        let start = self.start_frames;
        let wait = std::time::Duration::from_millis(20 * start as u64);
        for s in self.sources.values_mut().filter(|s| s.placed) {
            if !s.playing {
                // Or it waited as long as a full buffer takes: the end of a sentence, nothing more comes.
                s.playing = s.buf.len() >= start * FRAME || (!s.buf.is_empty() && s.pushed.is_some_and(|t| t.elapsed() >= wait));
            }
            if !s.playing {
                continue;
            }
            match s.buf.pop_front() {
                Some(v) => {
                    out[0] += v * s.gain[0];
                    out[1] += v * s.gain[1];
                }
                // Ran dry: buffer again before playing on.
                None => s.playing = false,
            }
        }
        out.map(|v| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 })
    }

    /// Fills interleaved device frames of `channels` at `rate`.
    pub fn fill(&mut self, out: &mut [f32], channels: usize, rate: u32) {
        let step = RATE as f64 / rate as f64;
        for frame in out.chunks_mut(channels) {
            self.pos += step;
            while self.pos >= 1.0 {
                self.prev = self.cur;
                self.cur = self.next_frame();
                self.pos -= 1.0;
            }
            let t = self.pos as f32;
            let [l, r] = [0, 1].map(|c| self.prev[c] + (self.cur[c] - self.prev[c]) * t);
            match frame {
                [m] => *m = (l + r) * 0.5,
                [a, b, rest @ ..] => {
                    *a = l;
                    *b = r;
                    rest.fill(0.0);
                }
                [] => {}
            }
        }
    }
}

/// A stream reported an error. On Windows any error ends the stream for good, with the device
/// still listed (its sound format changed, say), so it must be opened again. Elsewhere only a
/// lost device does; other errors pass.
fn stream_failed(what: &str, e: &cpal::StreamError, broken: &AtomicBool) {
    log::warn!(logger: crate::horizon::OWN_LOG, "{what} error: {e}");
    if cfg!(windows) || matches!(e, cpal::StreamError::DeviceNotAvailable) {
        broken.store(true, Relaxed);
    }
}

/// The open microphone and speaker; dropping it closes both.
pub struct Audio {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    /// The speaker opened (SVC's `getSoundManager() != null`).
    speaker: Arc<std::sync::atomic::AtomicBool>,
}

/// Device errors for the game thread to put in chat (SVC's `sendModErrorMessage`): key, detail.
pub static ERRORS: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());

fn report(key: &'static str, detail: String) {
    ERRORS.lock().unwrap_or_else(|e| e.into_inner()).push((key, detail));
}

impl Audio {
    /// Opens the named devices (empty: the system defaults). Microphone frames go to `mic`; the
    /// speaker plays `mixer`; no `mic` opens only the speaker. A device that fails to open is
    /// logged and left out.
    pub fn start(mic_name: &str, speaker_name: &str, mic: Option<SyncSender<Vec<f32>>>, mixer: Arc<Mutex<Mixer>>) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let (mic_name, speaker_name) = (mic_name.to_owned(), speaker_name.to_owned());
        let speaker = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let speaker_ok = speaker.clone();
        // cpal streams can't move between threads on every platform, so one thread owns them.
        let thread = std::thread::Builder::new()
            .name("VoiceChatAudio".into())
            .spawn(move || {
                let host = cpal::default_host();
                let broken: [Arc<AtomicBool>; 2] = Default::default();
                let open_mic = || {
                    open_input(&host, &mic_name, mic.clone()?, broken[0].clone())
                        .map_err(|e| {
                            log::warn!(logger: crate::horizon::OWN_LOG, "Microphone unavailable: {e}");
                            report("message.voicechat.microphone_unavailable", e.to_string());
                        })
                        .ok()
                };
                let open_speaker = || {
                    open_output(&host, &speaker_name, mixer.clone(), broken[1].clone())
                        .map_err(|e| {
                            log::warn!(logger: crate::horizon::OWN_LOG, "Speaker unavailable: {e}");
                            report("message.voicechat.speaker_unavailable", e.to_string());
                        })
                        .ok()
                };
                let mut input = open_mic();
                let mut output = open_speaker();
                speaker_ok.store(output.is_some(), std::sync::atomic::Ordering::Relaxed);
                // SVC's DeviceTracker: once a second, reopen a device that went away, or move
                // to the system default or the chosen device when it changes or comes back.
                let mut seen = [devices(&host, true), devices(&host, false)];
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(std::time::Duration::from_secs(1)) {
                    for (i, is_input) in [(0, true), (1, false)] {
                        let now = devices(&host, is_input);
                        let failed = broken[i].swap(false, Relaxed);
                        if now == seen[i] && !failed {
                            continue;
                        }
                        let (open, preferred) = if is_input { (input.as_ref().map(|s| s.1.as_str()), &mic_name) } else { (output.as_ref().map(|s| s.1.as_str()), &speaker_name) };
                        let change = failed || should_change(&now, open, preferred);
                        seen[i] = now;
                        if !change {
                            continue;
                        }
                        log::info!(logger: crate::horizon::OWN_LOG, "{} changed or failed; reopening", if is_input { "Microphone" } else { "Speaker" });
                        if is_input {
                            drop(input.take()); // close the old stream before opening another
                            input = open_mic();
                        } else {
                            drop(output.take());
                            output = open_speaker();
                            speaker_ok.store(output.is_some(), std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                }
                drop((input, output));
            })
            .ok();
        Self { stop: Some(stop), thread, speaker }
    }

    /// Whether the speaker is open; false until the audio thread has tried it.
    pub fn speaker_ok(&self) -> bool {
        self.speaker.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        // The thread closes the devices on its own: closing one can take a moment on Windows,
        // and waiting for it here froze the game while switching devices.
        self.stop.take();
        self.thread.take();
    }
}

/// The system's microphone (`input`) or speaker names, for the device pickers.
pub fn device_names(input: bool) -> Vec<String> {
    names(&cpal::default_host(), input)
}

fn names(host: &cpal::Host, input: bool) -> Vec<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let devices: Vec<cpal::Device> = if input { host.input_devices().map(|d| d.collect()) } else { host.output_devices().map(|d| d.collect()) }.unwrap_or_default();
    let mut names: Vec<String> = devices.iter().filter_map(|d| d.name().ok()).collect();
    names.dedup();
    names
}

/// The system default's name and every device's, as DeviceTracker compares them.
#[derive(PartialEq)]
struct Devices {
    default: Option<String>,
    all: Vec<String>,
}

fn devices(host: &cpal::Host, input: bool) -> Devices {
    use cpal::traits::{DeviceTrait, HostTrait};
    let default = if input { host.default_input_device() } else { host.default_output_device() };
    Devices { default: default.and_then(|d| d.name().ok()), all: names(host, input) }
}

/// SVC's `DeviceTracker.shouldChangeDevice`, after the device list changed: `open` is the
/// device in use, `preferred` the configured one (empty: the system default).
fn should_change(now: &Devices, open: Option<&str>, preferred: &str) -> bool {
    let Some(open) = open else { return true };
    if !now.all.iter().any(|d| d == open) {
        return true;
    }
    if preferred.is_empty() {
        return now.default.as_deref().is_some_and(|d| d != open);
    }
    preferred != open && now.all.iter().any(|d| d == preferred)
}

fn find(devices: Result<impl Iterator<Item = cpal::Device>, cpal::DevicesError>, name: &str) -> Option<cpal::Device> {
    if name.is_empty() {
        return None;
    }
    devices.ok()?.find(|d| d.name().is_ok_and(|n| n == name))
}

fn open_input(host: &cpal::Host, name: &str, mic: SyncSender<Vec<f32>>, broken: Arc<AtomicBool>) -> Result<(cpal::Stream, String), String> {
    let device = find(host.input_devices(), name).or_else(|| host.default_input_device()).ok_or("no input device")?;
    let config = device.default_input_config().map_err(|e| e.to_string())?;
    let (channels, rate) = (config.channels() as usize, config.sample_rate().0);
    let mut resampler = Resampler::new(rate, RATE);
    let mut frame = Vec::with_capacity(FRAME);
    let mut on_data = move |mono: f32| {
        resampler.push(mono, |s| {
            frame.push(s);
            if frame.len() == FRAME {
                // A full queue means the sender is behind: drop the frame rather than block audio.
                let _ = mic.try_send(std::mem::replace(&mut frame, Vec::with_capacity(FRAME)));
            }
        });
    };
    fn build<T: SizedSample>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        channels: usize,
        mut on_data: impl FnMut(f32) + Send + 'static,
        broken: Arc<AtomicBool>,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        f32: FromSample<T>,
    {
        device.build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                for f in data.chunks(channels) {
                    on_data(f.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32);
                }
            },
            move |e| stream_failed("Microphone", &e, &broken),
            None,
        )
    }
    let sc = config.config();
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, &sc, channels, move |s| on_data(s), broken),
        cpal::SampleFormat::I16 => build::<i16>(&device, &sc, channels, move |s| on_data(s), broken),
        cpal::SampleFormat::U16 => build::<u16>(&device, &sc, channels, move |s| on_data(s), broken),
        cpal::SampleFormat::I32 => build::<i32>(&device, &sc, channels, move |s| on_data(s), broken),
        f => return Err(format!("unsupported sample format {f}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    let name = device.name().unwrap_or_default();
    log::info!(logger: crate::horizon::OWN_LOG, "Microphone: {name} ({rate} Hz, {channels} ch)");
    Ok((stream, name))
}

fn open_output(host: &cpal::Host, name: &str, mixer: Arc<Mutex<Mixer>>, broken: Arc<AtomicBool>) -> Result<(cpal::Stream, String), String> {
    let device = find(host.output_devices(), name).or_else(|| host.default_output_device()).ok_or("no output device")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let (channels, rate) = (config.channels() as usize, config.sample_rate().0);
    fn build<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        channels: usize,
        rate: u32,
        mixer: Arc<Mutex<Mixer>>,
        broken: Arc<AtomicBool>,
    ) -> Result<cpal::Stream, cpal::BuildStreamError> {
        let mut scratch = Vec::new();
        device.build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                scratch.resize(data.len(), 0.0f32);
                mixer.lock().unwrap_or_else(|e| e.into_inner()).fill(&mut scratch, channels, rate);
                for (d, s) in data.iter_mut().zip(&scratch) {
                    *d = T::from_sample(*s);
                }
            },
            move |e| stream_failed("Speaker", &e, &broken),
            None,
        )
    }
    let sc = config.config();
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, &sc, channels, rate, mixer, broken),
        cpal::SampleFormat::I16 => build::<i16>(&device, &sc, channels, rate, mixer, broken),
        cpal::SampleFormat::U16 => build::<u16>(&device, &sc, channels, rate, mixer, broken),
        cpal::SampleFormat::I32 => build::<i32>(&device, &sc, channels, rate, mixer, broken),
        f => return Err(format!("unsupported sample format {f}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    let name = device.name().unwrap_or_default();
    log::info!(logger: crate::horizon::OWN_LOG, "Speaker: {name} ({rate} Hz, {channels} ch)");
    Ok((stream, name))
}

/// The mixer channel the mic test plays on.
pub const MIC_TEST: Uuid = Uuid::nil();

/// The mixer channel the speaker test plays on.
pub const TEST_SOUND: Uuid = Uuid::from_u128(0x7e57);

/// Our speaker test sound: three rising notes, softly faded, half a second at 48 kHz.
pub fn test_sound() -> Vec<f32> {
    [523.25f32, 659.25, 783.99]
        .iter()
        .flat_map(|f| {
            let n = RATE as usize * 3 / 20;
            (0..n).map(move |i| {
                let t = i as f32 / RATE as f32;
                let env = (i as f32 / 240.0).min(1.0) * (1.0 - i as f32 / n as f32).powi(2);
                (t * f * std::f32::consts::TAU).sin() * 0.3 * env
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_tracker_follows_svc() {
        let d = |default: &str, all: &[&str]| Devices { default: Some(default.into()), all: all.iter().map(|s| s.to_string()).collect() };
        assert!(should_change(&d("A", &["A"]), None, ""), "nothing open: try again");
        assert!(should_change(&d("A", &["A"]), Some("B"), "B"), "ours went away");
        assert!(should_change(&d("B", &["A", "B"]), Some("A"), ""), "the default moved");
        assert!(!should_change(&d("B", &["A", "B"]), Some("A"), "A"), "chosen one still there");
        assert!(should_change(&d("A", &["A", "C"]), Some("A"), "C"), "chosen one came back");
        assert!(!should_change(&d("A", &["A", "B"]), Some("A"), ""), "nothing for us");
        assert!(test_sound().len() == RATE as usize * 9 / 20 && test_sound().iter().all(|s| s.abs() <= 0.3));
        let mut m = Mixer::default();
        m.play(TEST_SOUND, &test_sound());
        m.push(Uuid::from_u128(1), &[0.5; FRAME]);
        m.clear();
        assert!(m.active(TEST_SOUND) && !m.active(Uuid::from_u128(1)), "voice off keeps the speaker test");
        m.push(MIC_TEST, &[0.5; FRAME]);
        m.clear();
        assert!(m.active(MIC_TEST), "and the mic test");
        let broken = AtomicBool::new(false);
        stream_failed("Speaker", &cpal::StreamError::DeviceNotAvailable, &broken);
        assert!(broken.load(Relaxed), "a lost stream is opened again");
    }

    #[test]
    fn a_new_voice_waits_for_its_volume() {
        let (mut m, id) = (Mixer::default(), Uuid::from_u128(1));
        let mut out = vec![0.0; 2 * FRAME];
        for _ in 0..2 {
            // Voice chat turned off and on in between forgets the volume: it waits again.
            m.clear();
            m.wait_for_gain(id);
            for _ in 0..4 {
                m.push(id, &[0.5; FRAME]);
            }
            m.fill(&mut out, 2, RATE);
            // The first sample still fades out of the last round.
            assert!(out[2..].iter().all(|v| *v == 0.0), "no volume yet");
            m.set_gain(id, [0.5; 2]);
            m.wait_for_gain(id);
            m.fill(&mut out, 2, RATE);
            assert_eq!(out[FRAME], 0.25, "nothing lost, at its own volume");
        }
    }

    #[test]
    fn resampler_keeps_the_rate_ratio() {
        let mut n = 0;
        let mut r = Resampler::new(44_100, 48_000);
        for _ in 0..44_100 {
            r.push(0.5, |_| n += 1);
        }
        assert!((47_999..=48_001).contains(&n), "{n}");
    }

    #[test]
    fn mixer_buffers_then_plays_with_gain() {
        let mut m = Mixer::default();
        let id = Uuid::from_u128(1);
        m.push(id, &[0.5; FRAME]);
        m.set_gain(id, [1.0, 0.0]);
        let mut out = vec![0.0; 2 * FRAME];
        m.fill(&mut out, 2, RATE);
        assert!(out.iter().all(|v| *v == 0.0), "one frame is under the start threshold");
        m.push(id, &[0.5; FRAME]);
        m.fill(&mut out, 2, RATE);
        assert_eq!((out[11], out[10]), (0.0, 0.5), "right silent, left at gain 1");
        assert!(m.active(id));
    }
}

