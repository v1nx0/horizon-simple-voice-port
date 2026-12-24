//! SVC's AudioRecorder: one 320 kbps stereo MP3 per player, with silence filling the gaps
//! between sentences so every file shares the session's timeline.

use crate::audio::RATE;
use crate::mp3::{Mp3Encoder, Mp3EncoderConfig};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const BITRATE: u32 = 320;
/// Files per session: a server sending audio on endless channels can't fill the disk with files.
const MAX_TRACKS: usize = 256;

enum Msg {
    /// A player's stereo audio, interleaved, heard `at` after the session started.
    Chunk(Uuid, std::time::Duration, Vec<f32>),
    Finish(Sender<Result<(), String>>),
}

pub struct Recorder {
    pub dir: PathBuf,
    start: Instant,
    tx: Sender<Msg>,
    /// Player names for the file names; the game thread keeps it filled.
    pub names: Arc<Mutex<HashMap<Uuid, String>>>,
    players: Arc<AtomicUsize>,
}

impl Recorder {
    /// SVC's `AudioRecorder.create`: `<destination or instance>/voicechat_recordings/<time>`.
    /// `quality` is SVC's `recording_quality`, LAME's `-q`: 0 best, 9 fastest.
    pub fn start(instance: &Path, destination: &str, quality: u8) -> std::io::Result<Self> {
        let base = if destination.trim().is_empty() { instance.join("voicechat_recordings") } else { PathBuf::from(destination.trim()) };
        let dir = base.join(folder_name(SystemTime::now()));
        std::fs::create_dir_all(&dir)?;
        let (tx, rx) = mpsc::channel();
        let names: Arc<Mutex<HashMap<Uuid, String>>> = Arc::default();
        let players: Arc<AtomicUsize> = Arc::default();
        let (d, n, p) = (dir.clone(), names.clone(), players.clone());
        std::thread::Builder::new().name("AudioRecorderThread".into()).spawn(move || write_session(rx, &d, &n, &p, quality))?;
        Ok(Self { dir, start: Instant::now(), tx, names, players })
    }

    /// Queues mono audio as a centred stereo chunk (the own microphone).
    pub fn mono(&self, id: Uuid, pcm: &[f32]) {
        self.stereo(id, pcm, [1.0; 2]);
    }

    /// Queues mono audio panned by `gain` (another player, as it plays).
    pub fn stereo(&self, id: Uuid, pcm: &[f32], gain: [f32; 2]) {
        let data = pcm.iter().flat_map(|s| [s * gain[0], s * gain[1]]).collect();
        let _ = self.tx.send(Msg::Chunk(id, self.start.elapsed(), data));
    }

    /// Writes out every file; the answer comes once they are on disk.
    pub fn finish(self) -> Receiver<Result<(), String>> {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(Msg::Finish(tx));
        rx
    }

    /// SVC's `getDuration`: `H:mm:ss`.
    pub fn duration(&self) -> String {
        let s = self.start.elapsed().as_secs();
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }

    /// SVC's `getStorage`: the bitrate times the time times the players, as Apache's
    /// `byteCountToDisplaySize` prints it.
    pub fn storage(&self) -> String {
        let size = self.start.elapsed().as_secs() * BITRATE as u64 * 1000 / 8 * self.players.load(Relaxed) as u64;
        match size {
            s if s >= 1 << 30 => format!("{} GB", s >> 30),
            s if s >= 1 << 20 => format!("{} MB", s >> 20),
            s if s >= 1 << 10 => format!("{} KB", s >> 10),
            s => format!("{s} bytes"),
        }
    }
}

struct Track {
    enc: Mp3Encoder,
    file: File,
    /// Samples per channel written so far.
    pos: u64,
}

fn write_session(rx: Receiver<Msg>, dir: &Path, names: &Mutex<HashMap<Uuid, String>>, players: &AtomicUsize, quality: u8) {
    let mut tracks: HashMap<Uuid, Track> = HashMap::new();
    let mut error = None;
    let done = loop {
        match rx.recv() {
            Ok(Msg::Chunk(id, at, data)) => {
                if error.is_some() {
                    continue;
                }
                if let Err(e) = append(&mut tracks, dir, names, id, at, &data, quality) {
                    log::error!(logger: crate::horizon::OWN_LOG, "Failed to record audio: {e}");
                    error = Some(e);
                }
                players.store(tracks.len(), Relaxed);
            }
            Ok(Msg::Finish(done)) => break Some(done),
            Err(_) => break None,
        }
    };
    for t in tracks.values_mut() {
        t.enc.finish();
        let tag = t.enc.lame_tag_frame().map(<[u8]>::to_vec);
        let result = drain(t).and_then(|()| match tag {
            // The Info tag frame, complete only now, over the first frame (gapless playback).
            Some(tag) => t.file.seek(SeekFrom::Start(0)).and_then(|_| t.file.write_all(&tag)).map_err(|e| e.to_string()),
            None => Ok(()),
        });
        if let Err(e) = result {
            error.get_or_insert(e);
        }
    }
    if let Some(done) = done {
        let _ = done.send(error.map_or(Ok(()), Err));
    }
}

fn append(tracks: &mut HashMap<Uuid, Track>, dir: &Path, names: &Mutex<HashMap<Uuid, String>>, id: Uuid, at: std::time::Duration, data: &[f32], quality: u8) -> Result<(), String> {
    if !tracks.contains_key(&id) {
        if tracks.len() >= MAX_TRACKS {
            return Ok(());
        }
        let name = names.lock().unwrap_or_else(|e| e.into_inner()).get(&id).filter(|n| !n.trim().is_empty()).cloned().unwrap_or_else(|| format!("system-{id}"));
        let file = create_track_file(dir, &file_name(&name)).map_err(|e| e.to_string())?;
        let enc = Mp3Encoder::new(Mp3EncoderConfig { bitrate_kbps: BITRATE, vbr_quality: None, effort: quality });
        tracks.insert(id, Track { enc, file, pos: 0 });
    }
    let t = tracks.get_mut(&id).expect("inserted above");
    let at = (at.as_secs_f64() * RATE as f64) as i64;
    let mut data = data;
    let gap = at - t.pos as i64;
    if gap < -(RATE as i64 / 10) {
        // More than 100 ms over what is already written: cut the overlap (SVC does the same).
        data = &data[((-gap) as usize * 2).min(data.len())..];
    } else if gap > 0 {
        // Silence in ten second pieces, as SVC writes it.
        let mut left = gap as usize;
        let ten = vec![0f32; RATE as usize * 10 * 2];
        while left > 0 {
            let n = left.min(RATE as usize * 10);
            t.enc.push_pcm_f32(&ten[..n * 2], 2, RATE).map_err(|e| format!("{e:?}"))?;
            left -= n;
        }
        t.pos += gap as u64;
    }
    t.enc.push_pcm_f32(data, 2, RATE).map_err(|e| format!("{e:?}"))?;
    t.pos += data.len() as u64 / 2;
    drain(t)
}

/// `<name>.mp3`, or `<name> (2).mp3` and on when two players share a name.
fn create_track_file(dir: &Path, name: &str) -> std::io::Result<File> {
    for n in 1.. {
        let path = if n == 1 { dir.join(format!("{name}.mp3")) } else { dir.join(format!("{name} ({n}).mp3")) };
        match File::create_new(path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => continue,
            other => return other,
        }
    }
    unreachable!()
}

fn drain(t: &mut Track) -> Result<(), String> {
    while let Ok(packet) = t.enc.next_packet() {
        t.file.write_all(&packet).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// SVC's `RECORDING_FILE_REPLACE_REGEX`: anything but letters, digits, `-`, `_` and spaces becomes `_`.
/// Windows device names (`CON`, `NUL`, `COM1`...) get a trailing `_`: `CON.mp3` would be the console.
fn file_name(name: &str) -> String {
    // A server can send names far longer than a file name may be.
    let mut out: String = name.chars().take(64).map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ') { c } else { '_' }).collect();
    let upper = out.trim_end().to_ascii_uppercase();
    let device = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4 && (upper.starts_with("COM") || upper.starts_with("LPT")) && upper.as_bytes()[3].is_ascii_digit());
    if device {
        out.push('_');
    }
    out
}

/// SVC's folder name, `yyyy-MM-dd-HH-mm-ss-SSS`.
/// shortcut: UTC, as std has no time zones; use the local zone if users ask.
fn folder_name(now: SystemTime) -> String {
    let ms = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}-{:02}-{:02}-{:02}-{:03}", rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_dates_and_a_session_with_a_gap() {
        assert_eq!(file_name("Steve.Jr/ä"), "Steve_Jr__");
        assert_eq!((file_name("CON"), file_name("com1"), file_name("Console")), ("CON_".into(), "com1_".into(), "Console".into()));
        assert_eq!(folder_name(UNIX_EPOCH + std::time::Duration::from_millis(1_766_059_445_123)), "2025-12-18-12-04-05-123");
        let dir = std::env::temp_dir().join(format!("vc-rec-{}", std::process::id()));
        let r = Recorder::start(&dir, "", 2).unwrap();
        let id = Uuid::from_u128(7);
        r.names.lock().unwrap().insert(id, "Alex".into());
        // A second player with the same name gets its own file.
        r.names.lock().unwrap().insert(Uuid::from_u128(8), "Alex".into());
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        r.mono(id, &tone);
        std::thread::sleep(std::time::Duration::from_millis(300));
        r.stereo(id, &tone, [0.2, 0.8]);
        r.mono(Uuid::from_u128(8), &tone);
        let out = r.dir.clone();
        r.finish().recv().unwrap().unwrap();
        let mp3 = std::fs::read(out.join("Alex.mp3")).unwrap();
        // Frame sync at the start, and at least the 300 ms gap of audio: 320 kbps is 40 kB/s.
        assert_eq!((mp3[0], mp3[1] & 0xE0), (0xFF, 0xE0));
        assert!(mp3.len() > 12_000, "{}", mp3.len());
        assert!(out.join("Alex (2).mp3").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// LAME's `-q` here: the full search (2) codes closer to the input than no shaping (9).
    #[test]
    fn long_names_fit_a_file_name() {
        assert_eq!(file_name(&"x".repeat(300)).len(), 64);
    }

    #[test]
    fn quality_setting_changes_the_coding() {
        let pcm: Vec<f32> = (0..48_000 * 2 * 2).map(|i| {
            let t = (i / 2) as f32 / 48_000.0;
            0.3 * (t * 440.0 * 6.283).sin() + 0.2 * (t * 3170.0 * 6.283).sin() + 0.1 * (t * 9100.0 * 6.283).sin()
        }).collect();
        let error = |q: u8| {
            let mut enc = Mp3Encoder::new(Mp3EncoderConfig { bitrate_kbps: 128, vbr_quality: None, effort: q });
            enc.push_pcm_f32(&pcm, 2, RATE).unwrap();
            enc.finish();
            let mut mp3 = Vec::new();
            while let Ok(p) = enc.next_packet() {
                mp3.extend(p);
            }
            let mut dec = crate::mp3::Mp3Decoder::new();
            dec.push(&mp3);
            let mut out = Vec::new();
            while let Ok(f) = dec.next_frame() {
                out.extend(f.samples);
            }
            assert!(out.len() >= pcm.len(), "decoded {} of {}", out.len(), pcm.len());
            // Mean squared error against the input at the best alignment (codec delay).
            let mse = (0..2400)
                .map(|lag| (24_000..72_000).map(|i| (out[(i + lag) * 2] - pcm[i * 2]).powi(2)).sum::<f32>() / 48_000.0)
                .fold(f32::MAX, f32::min);
            (mp3, mse)
        };
        let (best, best_err) = error(2);
        let (fast, fast_err) = error(9);
        assert_ne!(best, fast, "quality must change the coded frames");
        assert!(best_err < fast_err, "q2 {best_err} vs q9 {fast_err}");
    }
}
