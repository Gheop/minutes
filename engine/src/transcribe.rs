//! Transcription after the meeting, in-process with whisper.cpp (whisper-rs).
//!
//! Both tracks are mixed and transcribed in one pass, so there is one timeline
//! and nothing to merge. The speaker of every phrase is then read off the two
//! tracks, like whisper.cpp's `--diarize`: where the mic carries more energy it
//! is "You", where the computer audio does it is "Remote". Echo of the other
//! side in the mic (no headset) is always quieter than the original, so it does
//! not turn into a line of its own.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use whisper_rs::{
    DtwMode, DtwParameters, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
};

use crate::APP_NAME;
use crate::audio::{CHANNELS, RATE};

pub const WHISPER_RATE: usize = 16_000;

/// (code, label) in the order of the dropdown. "auto" lets whisper detect it.
pub const LANGUAGES: [(&str, &str); 8] = [
    ("auto", "Auto-detect"),
    ("en", "English"),
    ("nl", "Dutch"),
    ("de", "German"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
];

/// What the transcription reports while it runs.
#[derive(Debug, Clone)]
pub enum Event {
    Stage(String),
    /// Overall progress over both tracks, 0.0 to 1.0.
    Progress(f64),
    /// A freshly transcribed line.
    Segment(String),
    /// Always the last event. whisper-rs leaks the boxed callbacks that hold a
    /// sender, so the channel never closes on its own; wait for this instead.
    Finished,
}

pub type Events = async_channel::Sender<Event>;
/// Set to true to stop a running transcription.
pub type Abort = Arc<AtomicBool>;

pub const CANCELLED: &str = "transcription cancelled";

#[derive(Debug, Clone)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker: String,
    pub text: String,
}

/// A word as whisper heard it: when, on the recording's timeline, and how
/// sure it was of it (the lowest probability of its tokens).
#[derive(Debug, Clone)]
pub struct Heard {
    pub text: String,
    pub at_ms: i64,
    pub sure: f32,
}

pub struct Transcript {
    pub segments: Vec<Segment>,
    /// Every word, for telling which ones whisper was unsure of.
    pub heard: Vec<Heard>,
    /// The language used or detected, as a whisper code.
    pub language: String,
    pub duration_secs: i64,
}

pub(crate) fn emit(events: &Events, event: Event) {
    let _ = events.send_blocking(event);
}

// ---------------------------------------------------------------------------
// Audio loading

/// Loads a track as 16 kHz mono f32. A `.raw` file is the app's own staging
/// format (s16le, 48 kHz, stereo); anything else is decoded by ffmpeg.
pub fn load_track(path: &Path) -> Result<Vec<f32>, String> {
    if path.extension().is_some_and(|e| e == "raw") {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let frame = 2 * CHANNELS as usize;
        let mono: Vec<f32> = bytes
            .chunks_exact(frame)
            .map(|f| {
                let sum: f32 = f
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|s| f32::from(i16::from_le_bytes(*s)))
                    .sum();
                sum / CHANNELS as f32 / 32768.0
            })
            .collect();
        Ok(downsample(&mono, RATE as usize / WHISPER_RATE))
    } else {
        decode_with_ffmpeg(path)
    }
}

fn decode_with_ffmpeg(path: &Path) -> Result<Vec<f32>, String> {
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(path)
        .args([
            "-f",
            "f32le",
            "-ac",
            "1",
            "-ar",
            &WHISPER_RATE.to_string(),
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg could not decode {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

/// Decimates by an integer `factor` behind a windowed-sinc low-pass filter.
fn downsample(input: &[f32], factor: usize) -> Vec<f32> {
    if factor <= 1 {
        return input.to_vec();
    }
    const TAPS: usize = 63;
    // Cut off a little below the new Nyquist frequency.
    let cutoff = 0.9 / (2.0 * factor as f64);
    let mid = (TAPS / 2) as f64;
    let mut kernel: Vec<f32> = (0..TAPS)
        .map(|i| {
            let x = i as f64 - mid;
            let sinc = if x == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
            };
            let t = 2.0 * std::f64::consts::PI * i as f64 / (TAPS - 1) as f64;
            let blackman = 0.42 - 0.5 * t.cos() + 0.08 * (2.0 * t).cos();
            (sinc * blackman) as f32
        })
        .collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);

    let half = TAPS / 2;
    (0..input.len() / factor)
        .map(|n| {
            let center = n * factor;
            kernel
                .iter()
                .enumerate()
                .map(|(k, weight)| {
                    let i = center as isize + k as isize - half as isize;
                    if i < 0 || i as usize >= input.len() {
                        0.0
                    } else {
                        input[i as usize] * weight
                    }
                })
                .sum()
        })
        .collect()
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

fn ms_to_sample(ms: i64) -> usize {
    ms.max(0) as usize * WHISPER_RATE / 1000
}

fn sample_to_ms(sample: usize) -> i64 {
    (sample * 1000 / WHISPER_RATE) as i64
}

/// Below about -50 dBFS there is no speech to find, only hallucinations.
fn is_silent(samples: &[f32]) -> bool {
    samples.iter().fold(0.0f32, |m, s| m.max(s.abs())) < 0.003
}

/// How loud a track is while something is said, and its floor: the 95th and
/// 10th percentiles of its 30 ms frame levels, so pauses do not drag the first
/// down. Frames of digital silence (a muted microphone writes zeros) count for
/// neither.
fn active_level(samples: &[f32]) -> (f32, f32) {
    let mut levels: Vec<f32> = samples
        .chunks(WHISPER_RATE * 30 / 1000)
        .map(rms)
        .filter(|&level| level > 1e-6)
        .collect();
    if levels.is_empty() {
        return (0.0, 0.0);
    }
    levels.sort_by(f32::total_cmp);
    (levels[levels.len() * 95 / 100], levels[levels.len() / 10])
}

/// Leaves everything below 0.8 alone and bends what is above it towards 1.0.
fn soft_clip(x: f32) -> f32 {
    const KNEE: f32 = 0.8;
    if x.abs() <= KNEE {
        x
    } else {
        x.signum() * (KNEE + (1.0 - KNEE) * ((x.abs() - KNEE) / (1.0 - KNEE)).tanh())
    }
}

/// A track brought to the speaking level whisper gets (see `track_gain`).
fn level(track: &[f32], faint_speech: bool) -> Vec<f32> {
    mix_with(track, track_gain(track, faint_speech), &[], 1.0)
}

/// The gain that brings `track` to a similar speaking level as the others,
/// so a quiet side is not drowned by a loud one; a track that is only noise
/// is left as it is rather than boosted. `faint_speech`: see `gain_for`.
fn track_gain(track: &[f32], faint_speech: bool) -> f32 {
    let (level, floor) = active_level(track);
    gain_for(level, floor, is_silent(track), faint_speech)
}

/// The gain that brings a track speaking at `level`, above a floor at
/// `floor`, to the level whisper gets. Up to 8 times, and none below 0.003,
/// where a track is taken for noise. With `faint_speech`, a track that stands
/// far above its own floor (the pauses between words, where a hiss or a hum is
/// flat) is speech however faint, and is brought up as far as it needs, 64
/// times at most: a clear voice at -63 dB was dropped whole without it. Not
/// for your microphone: the other people's voices that leak into it would be
/// brought up with yours and taken for you.
fn gain_for(level: f32, floor: f32, silent: bool, faint_speech: bool) -> f32 {
    const TARGET: f32 = 0.1;
    let speech = faint_speech && level >= 8.0 * floor.max(1e-6);
    if silent || (level < 0.003 && !speech) {
        return 1.0;
    }
    let most = if speech { 64.0 } else { 8.0 };
    (TARGET / level.max(1e-6)).clamp(0.25, most)
}

fn mix_with(mic: &[f32], mic_gain: f32, computer: &[f32], computer_gain: f32) -> Vec<f32> {
    (0..mic.len().max(computer.len()))
        .map(|i| {
            let m = mic.get(i).copied().unwrap_or(0.0) * mic_gain;
            let c = computer.get(i).copied().unwrap_or(0.0) * computer_gain;
            soft_clip(m + c)
        })
        .collect()
}

/// Who speaks when: one side of a recording (its own track, so its own
/// speaker, split further when several voices share it), or the voices found
/// in a single imported file.
#[derive(Clone)]
enum Speakers {
    /// Everything on this track is `label`; with turns, `label 1`, `label 2`, ...
    Side(&'static str, Vec<crate::diarize::Turn>),
    Turns(Vec<crate::diarize::Turn>),
}

impl Speakers {
    fn speaker(&self, start_ms: i64, end_ms: i64) -> String {
        match self {
            Speakers::Side(label, turns) if turns.is_empty() => (*label).to_owned(),
            Speakers::Side(label, turns) => format!(
                "{label} {}",
                crate::diarize::speaker_at(turns, start_ms, end_ms) + 1
            ),
            Speakers::Turns(turns) => {
                format!(
                    "Speaker {}",
                    crate::diarize::speaker_at(turns, start_ms, end_ms) + 1
                )
            }
        }
    }

    /// Where `speaker` starts talking near `around_ms`, if that can be told
    /// more precisely than whisper's word times.
    fn takeover_ms(&self, speaker: &str, around_ms: i64) -> Option<i64> {
        let (turns, prefix) = match self {
            Speakers::Side(label, turns) => (turns, format!("{label} ")),
            Speakers::Turns(turns) => (turns, "Speaker ".to_owned()),
        };
        let index = speaker.strip_prefix(&prefix)?.parse::<usize>().ok()?;
        crate::diarize::turn_start_near(turns, index.checked_sub(1)?, around_ms)
    }

    /// With diarization a whisper segment can hold two voices without a
    /// sentence end between them, so a line is also cut at a pause where the
    /// speaker changes. Never inside a run of words: a sentence stays whole.
    fn cuts_at_pauses(&self) -> bool {
        match self {
            Speakers::Side(_, turns) => !turns.is_empty(),
            Speakers::Turns(_) => true,
        }
    }
}

/// A stretch with sound in it, in samples of the mix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Region {
    /// Where the region starts, including some padding before the sound.
    pub(crate) start: usize,
    /// Where the sound itself starts.
    pub(crate) onset: usize,
    pub(crate) end: usize,
}

pub(crate) const FRAME: usize = WHISPER_RATE * 30 / 1000;

/// Frames of `track` with sound in them: above four times its own noise floor.
fn active_frames(track: &[f32], frames: usize) -> Vec<bool> {
    let energies: Vec<f32> = track.chunks(FRAME).map(rms).collect();
    let mut sorted = energies.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted.get(sorted.len() / 10).copied().unwrap_or(0.0);
    frames_above(track, frames, threshold_for(floor))
}

/// Four times the noise floor, a frame's level in 10 being below it.
fn threshold_for(floor: f32) -> f32 {
    (floor * 4.0).max(0.002)
}

fn frames_above(track: &[f32], frames: usize, threshold: f32) -> Vec<bool> {
    let mut active = vec![false; frames];
    for (i, energy) in track.chunks(FRAME).map(rms).enumerate().take(frames) {
        if energy >= threshold {
            active[i] = true;
        }
    }
    active
}

/// Finds the parts with sound in them, by frame energy against the noise floor.
/// Generous padding keeps word edges intact.
fn speech_regions(tracks: &[&[f32]], len: usize) -> Vec<Region> {
    let frames = len.div_ceil(FRAME);
    // Each track gets its own threshold: steady sound on one side (music, a
    // fan, a noisy line) must not hide the speech on the other side.
    let mut active = vec![false; frames];
    for track in tracks {
        for (a, on) in active.iter_mut().zip(active_frames(track, frames)) {
            *a |= on;
        }
    }
    regions_from(&active, len)
}

/// The parts of the (levelled) mic with your own voice in them. Through
/// speakers the other side leaks into the mic, delayed a little and always
/// quieter than on its own track. A mic frame only counts when it is at least
/// half as loud as the loudest computer audio around it (echo trails behind),
/// and only in runs of a few frames, so the gaps between their words do not
/// let the echo through either.
fn own_speech_regions(mic: &[f32], computer: &[f32]) -> Vec<Region> {
    let frames = mic.len().div_ceil(FRAME);
    own_speech_in(mic, computer, active_frames(mic, frames))
}

/// `own_speech_regions`, from the mic frames above its threshold.
fn own_speech_in(mic: &[f32], computer: &[f32], mut active: Vec<bool>) -> Vec<Region> {
    const AROUND: usize = 3;
    const RUN: usize = 3;
    let frames = active.len();
    let level = |t: &[f32]| -> Vec<f32> {
        (0..frames)
            .map(|i| rms(&t[(i * FRAME).min(t.len())..((i + 1) * FRAME).min(t.len())]))
            .collect()
    };
    let (own, other) = (level(mic), level(computer));
    for (i, a) in active.iter_mut().enumerate() {
        let loudest = other[i.saturating_sub(AROUND)..(i + AROUND + 1).min(frames)]
            .iter()
            .fold(0.0f32, |m, v| m.max(*v));
        if own[i] * 2.0 < loudest {
            *a = false;
        }
    }
    // Drop runs shorter than RUN frames.
    let mut i = 0;
    while i < frames {
        if !active[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < frames && active[i] {
            i += 1;
        }
        if i - start < RUN {
            active[start..i].iter_mut().for_each(|a| *a = false);
        }
    }
    regions_from(&active, mic.len())
}

fn regions_from(active: &[bool], len: usize) -> Vec<Region> {
    const PAD: usize = WHISPER_RATE * 300 / 1000;
    const MERGE_GAP: usize = WHISPER_RATE * 800 / 1000;
    let mut regions: Vec<Region> = Vec::new();
    for (i, _) in active.iter().enumerate().filter(|(_, a)| **a) {
        let onset = i * FRAME;
        let start = onset.saturating_sub(PAD);
        let end = ((i + 1) * FRAME + PAD).min(len);
        match regions.last_mut() {
            Some(last) if start <= last.end + MERGE_GAP => last.end = last.end.max(end),
            _ => regions.push(Region { start, onset, end }),
        }
    }
    regions
}

/// The regions glued together with a pause in between, and where each one
/// starts in the glued buffer. Whisper invents text in long silences and
/// places timestamps badly after them, so it only gets the parts with sound;
/// the map puts every timestamp back on the real timeline.
struct Glued {
    samples: Vec<f32>,
    /// (offset in `samples`, region)
    map: Vec<(usize, Region)>,
}

/// Silence between two glued stretches: long enough for whisper to start a
/// new segment at every join.
const GAP: usize = WHISPER_RATE * 700 / 1000;

impl Glued {
    fn new(mix: &[f32], regions: &[Region]) -> Self {
        let mut samples = Vec::new();
        let mut map = Vec::new();
        for region in regions {
            if !samples.is_empty() {
                samples.extend(std::iter::repeat_n(0.0, GAP));
            }
            map.push((samples.len(), *region));
            samples.extend_from_slice(&mix[region.start..region.end]);
        }
        Glued { samples, map }
    }

    /// A time in the glued buffer as (ms on the real timeline, region index).
    fn locate(&self, glued_ms: i64) -> (i64, usize) {
        locate(&self.map, glued_ms)
    }

    /// Speaker turns found in the glued buffer, moved to the real timeline.
    fn turns_on_timeline(&self, turns: Vec<crate::diarize::Turn>) -> Vec<crate::diarize::Turn> {
        turns_on_timeline(&self.map, turns)
    }
}

fn turns_on_timeline(
    map: &[(usize, Region)],
    turns: Vec<crate::diarize::Turn>,
) -> Vec<crate::diarize::Turn> {
    turns
        .into_iter()
        .map(|t| crate::diarize::Turn {
            start_ms: locate(map, t.start_ms).0,
            end_ms: locate(map, t.end_ms).0,
            ..t
        })
        .collect()
}

fn locate(map: &[(usize, Region)], glued_ms: i64) -> (i64, usize) {
    let at = ms_to_sample(glued_ms);
    let index = map
        .iter()
        .rposition(|(offset, _)| *offset <= at)
        .unwrap_or(0);
    let Some((offset, region)) = map.get(index).copied() else {
        return (glued_ms, 0);
    };
    let sample = region.start + (at - offset.min(at)).min(region.end - region.start);
    (sample_to_ms(sample), index)
}

// ---------------------------------------------------------------------------
// Model

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local/share"))
}

/// Where downloaded models live: `$XDG_DATA_HOME/minutes/models`.
pub fn models_dir() -> PathBuf {
    data_dir().join(APP_NAME).join("models")
}

/// Downloads `url` to `target` through a `.part` file, reporting progress as
/// "`label` 42%". The file only takes its place when its SHA-256 is `sha256`:
/// a model changed upstream, or on the way, is never loaded.
#[allow(clippy::too_many_arguments)]
pub fn download(
    url: &str,
    target: &Path,
    label: &str,
    min_bytes: u64,
    sha256: &str,
    events: &Events,
    abort: &Abort,
) -> Result<(), String> {
    use sha2::Digest;
    let dir = target.parent().expect("model path has a parent");
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    emit(events, Event::Stage(label.to_owned()));

    let response = ureq::get(url)
        .call()
        .map_err(|e| format!("could not download {url}: {e}"))?;
    let total = response.body().content_length();
    let mut reader = response.into_body().into_reader();
    let mut file = BufWriter::new(File::create(&part).map_err(|e| e.to_string())?);
    let mut buf = vec![0u8; 1 << 16];
    let mut hash = sha2::Sha256::new();
    let (mut done, mut last_pct) = (0u64, u64::MAX);
    loop {
        if abort.load(Ordering::Relaxed) {
            drop(file);
            let _ = std::fs::remove_file(&part);
            return Err(CANCELLED.into());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("download interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        hash.update(&buf[..n]);
        done += n as u64;
        if let Some(total) = total.filter(|t| *t > 0) {
            let pct = done * 100 / total;
            if pct != last_pct {
                last_pct = pct;
                emit(events, Event::Stage(format!("{label} {pct}%")));
                emit(events, Event::Progress(done as f64 / total as f64));
            }
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    if total.is_some_and(|t| t != done) || done < min_bytes {
        let _ = std::fs::remove_file(&part);
        return Err(format!("the download of {url} was incomplete"));
    }
    let got = hex(&hash.finalize());
    if !got.eq_ignore_ascii_case(sha256) {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{url} is not the expected file (SHA-256 {got}, expected {sha256}); it was not kept"
        ));
    }
    std::fs::rename(&part, target).map_err(|e| e.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// The preview while a call goes on (see `live.rs`)

/// 48 kHz to whisper's 16 kHz a piece at a time, giving the same samples as
/// `downsample` over the whole track: it keeps enough of the input on each
/// side of what it gives out for the filter.
pub(crate) struct Downsampler {
    pending: Vec<f32>,
}

impl Downsampler {
    const FACTOR: usize = RATE as usize / WHISPER_RATE;
    /// More than half the filter, and a whole number of output samples.
    const CONTEXT: usize = 96;

    pub(crate) fn new() -> Self {
        Self {
            pending: vec![0.0; Self::CONTEXT],
        }
    }

    /// Takes 48 kHz mono samples; gives back the 16 kHz ones they complete.
    pub(crate) fn push(&mut self, input: &[f32]) -> Vec<f32> {
        self.pending.extend_from_slice(input);
        let len = self.pending.len();
        if len < 2 * Self::CONTEXT + Self::FACTOR {
            return Vec::new();
        }
        let first = Self::CONTEXT / Self::FACTOR;
        let last = (len - Self::CONTEXT).div_ceil(Self::FACTOR);
        let out = downsample(&self.pending, Self::FACTOR)[first..last].to_vec();
        self.pending.drain(..last * Self::FACTOR - Self::CONTEXT);
        out
    }
}

/// Raw s16le stereo bytes, as the recording writes them, to 48 kHz mono.
pub(crate) fn raw_to_mono(bytes: &[u8]) -> Vec<f32> {
    let frame = 2 * CHANNELS as usize;
    bytes
        .chunks_exact(frame)
        .map(|f| {
            let sum: f32 = f
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| f32::from(i16::from_le_bytes(*s)))
                .sum();
            sum / CHANNELS as f32 / 32768.0
        })
        .collect()
}

/// For the preview: each side levelled like `transcribe` does, and its
/// stretches of speech so far: (mic, its stretches, computer, its stretches).
/// What the preview knows of one side's whole recording, kept up to date as
/// it grows: its loudest sample and the level of each frame. Looking at the
/// whole recording again twice a second took a second per look after a
/// quarter of an hour.
#[derive(Default)]
pub(crate) struct Levels {
    peak: f32,
    frames: Vec<f32>,
}

impl Levels {
    /// Takes in the whole frames up to `heard` not counted yet, from
    /// `samples`, the side's recording from sample `base` on.
    pub(crate) fn update(&mut self, samples: &[f32], base: usize, heard: usize) {
        for start in (self.counted()..heard / FRAME * FRAME).step_by(FRAME) {
            let frame = &samples[start - base..start - base + FRAME];
            self.peak = frame.iter().fold(self.peak, |m, s| m.max(s.abs()));
            self.frames.push(rms(frame));
        }
    }

    /// Where the frames counted end: the samples before are no longer needed.
    pub(crate) fn counted(&self) -> usize {
        self.frames.len() * FRAME
    }

    /// The level `per_cent` of the frames are below.
    fn percentile(&self, per_cent: usize) -> f32 {
        if self.frames.is_empty() {
            return 0.0;
        }
        let mut levels = self.frames.clone();
        let at = levels.len() * per_cent / 100;
        *levels.select_nth_unstable_by(at, f32::total_cmp).1
    }

    /// The gain `mix` would give this side.
    fn gain(&self, faint_speech: bool) -> f32 {
        // As `active_level` measures it, digital silence left out.
        let mut levels: Vec<f32> = self.frames.iter().copied().filter(|&l| l > 1e-6).collect();
        levels.sort_by(f32::total_cmp);
        let at = |per_cent: usize| {
            levels
                .get(levels.len() * per_cent / 100)
                .copied()
                .unwrap_or(0.0)
        };
        gain_for(at(95), at(10), self.peak < 0.003, faint_speech)
    }
}

/// For the preview: both sides of a stretch of the recording starting at
/// sample `from`, a whole number of frames in, levelled as `mix` does it,
/// with the stretches of speech in each on the recording's timeline. Gains
/// and noise floors come from the whole recording's `levels`, so looking at
/// part of it finds what looking at all of it would.
pub(crate) fn preview_regions(
    mic: &[f32],
    computer: &[f32],
    from: usize,
    levels: &[Levels; 2],
) -> (Vec<f32>, Vec<Region>, Vec<f32>, Vec<Region>) {
    let gains = [levels[0].gain(false), levels[1].gain(true)];
    let (mic, computer) = (
        mix_with(mic, gains[0], &[], 1.0),
        mix_with(computer, gains[1], &[], 1.0),
    );
    // The floor of a levelled track is its raw floor times its gain: soft
    // clipping only bends the loudest frames.
    let threshold = |side: usize| threshold_for(levels[side].percentile(10) * gains[side]);
    let frames = |track: &[f32]| track.len().div_ceil(FRAME);
    let mic_regions = own_speech_in(
        &mic,
        &computer,
        frames_above(&mic, frames(&mic), threshold(0)),
    );
    let computer_regions = regions_from(
        &frames_above(&computer, frames(&computer), threshold(1)),
        computer.len(),
    );
    let moved = |regions: Vec<Region>| {
        regions
            .into_iter()
            .map(|r| Region {
                start: r.start + from,
                onset: r.onset + from,
                end: r.end + from,
            })
            .collect()
    };
    (mic, moved(mic_regions), computer, moved(computer_regions))
}

/// For the preview: the lines of some stretches of one side, all given to
/// `label`, with the text heard before on that side as whisper's context.
/// `track` starts at sample `from` of the recording; the stretches and the
/// lines are on the recording's timeline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn preview_pass(
    context: &WhisperContext,
    track: &[f32],
    from: usize,
    regions: &[Region],
    label: &'static str,
    language: &str,
    earlier: &str,
    abort: &Abort,
) -> Result<Vec<Segment>, String> {
    let quiet = async_channel::unbounded().0;
    let speakers = Speakers::Side(label, Vec::new());
    let regions: Vec<Region> = regions
        .iter()
        .map(|r| Region {
            start: r.start - from,
            onset: r.onset - from,
            end: r.end - from,
        })
        .collect();
    let shift = sample_to_ms(from);
    side_pass(
        Engine::Whisper(context),
        track,
        &regions,
        &speakers,
        language,
        (0.0, 1.0),
        false,
        earlier,
        true,
        &quiet,
        abort,
    )
    .map(|pass| {
        pass.lines
            .into_iter()
            .map(|l| Segment {
                start_ms: l.start_ms + shift,
                end_ms: l.end_ms + shift,
                ..l
            })
            .collect()
    })
}

/// A call transcribed while it goes on, the way the transcript after the call
/// does it, so that after Stop only the last stretches are left to
/// transcribe. For each side (you, then the other side), its words up to a
/// sample of the recording.
///
/// The gains and noise floors are those known when each batch goes: on two
/// recorded meetings, 6 % of the other side's words differ from the
/// transcript made after the call, which is no better or worse, only
/// different.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Ahead {
    sides: [AheadSide; 2],
    /// What "auto" turned out to be.
    detected: Option<String>,
    /// The speaker model failed: the voices are left to the transcript.
    deaf: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct AheadSide {
    done: usize,
    words: Vec<LocatedWord>,
    /// The stretches transcribed so far, glued one after the other as the
    /// engine got them, for the speaker model, and where each is on the
    /// call's timeline.
    heard: crate::nemotron::Stream,
    map: Vec<(usize, Region)>,
    /// The voices told apart on this side, on the call's timeline, once
    /// found: empty when one voice was heard. None leaves it to the
    /// transcript after Stop.
    voices: Option<Vec<crate::diarize::Turn>>,
}

impl AheadSide {
    /// Gives the speaker model `glued`, cut from the track from sample
    /// `from` on, after what it was given, and keeps where it is.
    fn glue(&mut self, glued: &Glued, from: usize) {
        if !self.heard.is_empty() {
            self.heard.push(&[0.0; GAP]);
        }
        let at = self.heard.len();
        self.map.extend(glued.map.iter().map(|(offset, r)| {
            (
                at + offset,
                Region {
                    start: from + r.start,
                    onset: from + r.onset,
                    end: from + r.end,
                },
            )
        }));
        self.heard.push(&glued.samples);
    }

    /// The text so far, whisper's context for what comes next.
    fn earlier(&self) -> String {
        let words: Vec<&str> = self.words.iter().map(|w| w.text.as_str()).collect();
        words.join(" ")
    }

    /// The numbers the next stretch and the next segment take.
    fn next_numbers(&self) -> (usize, usize) {
        self.words
            .last()
            .map_or((0, 0), |w| (w.region + 1, w.segment + 1))
    }
}

impl Ahead {
    /// A stretch is ended when this much has been heard after it.
    const SETTLED: usize = 2 * WHISPER_RATE;
    /// The engine gets this much speech at a time. Whisper: less loses
    /// context, and each pass costs a 30 s window anyway. Cohere has no
    /// context from earlier passes: on a 74-minute meeting, it wrote 124 of
    /// the 130 work terms it writes after the call with 20 s, 127 with 60 s
    /// as with 120 s.
    fn batch(engine: Engine) -> usize {
        match engine {
            Engine::Whisper(_) => 20 * WHISPER_RATE,
            Engine::Cohere(_) => 60 * WHISPER_RATE,
        }
    }
    /// Or what there is once this much is waiting, so a side that says little
    /// does not keep the whole call in memory.
    const LONGEST_WAIT: usize = 120 * WHISPER_RATE;

    /// Where the samples of both sides are still needed from.
    pub(crate) fn needs_from(&self) -> usize {
        self.sides[0].done.min(self.sides[1].done) / FRAME * FRAME
    }

    /// Transcribes the stretches of each side that have ended, once there
    /// are enough of them. `mic` and `computer` are the recording from sample
    /// `base` (at most `needs_from`) to `heard`; `levels` know all of it.
    /// Says whether it transcribed anything. With `voices`, the speaker
    /// model also goes over what was transcribed, to tell the voices apart
    /// by the end of the call (see `finish_voices`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step(
        &mut self,
        engine: Engine,
        mut voices: Option<&mut crate::nemotron::Model>,
        mic: &[f32],
        computer: &[f32],
        base: usize,
        heard: usize,
        levels: &[Levels; 2],
        language: &str,
        abort: &Abort,
    ) -> Result<bool, String> {
        let mut any = false;
        for side in 0..2 {
            any |= self.step_side(
                side,
                engine,
                voices.as_deref_mut(),
                mic,
                computer,
                base,
                heard,
                levels,
                language,
                abort,
            )?;
        }
        Ok(any)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_side(
        &mut self,
        side: usize,
        engine: Engine,
        voices: Option<&mut crate::nemotron::Model>,
        mic: &[f32],
        computer: &[f32],
        base: usize,
        heard: usize,
        levels: &[Levels; 2],
        language: &str,
        abort: &Abort,
    ) -> Result<bool, String> {
        let done = self.sides[side].done;
        let Some((from, track, regions)) = self.stretches(side, mic, computer, base, heard, levels)
        else {
            return Ok(false);
        };
        if regions.is_empty() {
            // Nothing said since: no need to look back there.
            self.sides[side].done = done.max(heard - WHISPER_RATE);
            return Ok(false);
        }
        let settled: Vec<Region> = regions
            .into_iter()
            .filter(|r| from + r.end + Self::SETTLED <= heard)
            .collect();
        let speech: usize = settled.iter().map(|r| r.end - r.start).sum();
        let Some(last) = settled
            .last()
            .filter(|_| speech >= Self::batch(engine) || heard - from >= Self::LONGEST_WAIT)
        else {
            return Ok(false);
        };
        let language = self.detected.as_deref().unwrap_or(language);
        let label = [crate::meeting::DEFAULT_YOU, crate::meeting::DEFAULT_REMOTE][side];
        let glued = Glued::new(&track, &settled);
        let (words, detected) = run_engine(
            engine,
            &glued,
            &Speakers::Side(label, Vec::new()),
            language,
            &self.sides[side].earlier(),
            false,
            (0.0, 1.0),
            &async_channel::unbounded().0,
            abort,
        )?;
        if language == "auto" {
            self.detected = detected;
        }
        let shift = sample_to_ms(from);
        let (region, segment) = self.sides[side].next_numbers();
        self.sides[side].words.extend(
            place_words(&words, &glued, region, segment)
                .into_iter()
                .map(|w| LocatedWord {
                    start_ms: w.start_ms + shift,
                    end_ms: w.end_ms + shift,
                    onset_ms: w.onset_ms + shift,
                    ..w
                }),
        );
        self.sides[side].done = from + last.end;
        if let Some(model) = voices.filter(|_| !self.deaf) {
            self.sides[side].glue(&glued, from);
            self.listen(model, side, false, abort)?;
        }
        Ok(true)
    }

    /// The stretches of `side` with sound in them from where it is
    /// transcribed up to `heard`, in its track from sample `from` on, as
    /// `transcribe` finds them; None while there is too little to look at.
    fn stretches(
        &self,
        side: usize,
        mic: &[f32],
        computer: &[f32],
        base: usize,
        heard: usize,
        levels: &[Levels; 2],
    ) -> Option<(usize, Vec<f32>, Vec<Region>)> {
        let done = self.sides[side].done;
        let from = done / FRAME * FRAME;
        if from < base || heard <= from + WHISPER_RATE {
            return None;
        }
        // Your stretches are those where the mic is not only the other side
        // leaking in.
        let gains = [levels[0].gain(false), levels[1].gain(true)];
        let window = |track: &[f32], side: usize| {
            mix_with(&track[from - base..heard - base], gains[side], &[], 1.0)
        };
        let threshold = threshold_for(levels[side].percentile(10) * gains[side]);
        let (track, regions) = if side == 0 {
            let (track, other) = (window(mic, 0), window(computer, 1));
            let active = frames_above(&track, track.len().div_ceil(FRAME), threshold);
            let regions = own_speech_in(&track, &other, active);
            (track, regions)
        } else {
            let track = window(computer, 1);
            let active = frames_above(&track, track.len().div_ceil(FRAME), threshold);
            let regions = regions_from(&active, track.len());
            (track, regions)
        };
        let regions = regions
            .into_iter()
            .filter(|r| from + r.start >= done)
            .collect();
        Some((from, track, regions))
    }

    /// Runs the speaker model over what `side` has been given; with `last`,
    /// to the end, and the voices found. A failure leaves the voices to the
    /// transcript.
    fn listen(
        &mut self,
        model: &mut crate::nemotron::Model,
        side: usize,
        last: bool,
        abort: &Abort,
    ) -> Result<(), String> {
        let quiet = async_channel::unbounded().0;
        let kept = &mut self.sides[side];
        match model.advance(&mut kept.heard, last, &quiet, abort) {
            Ok(()) => {}
            Err(e) if e == CANCELLED => return Err(e),
            Err(e) => {
                crate::warn(format!("the voices are left for after the call: {e}"));
                self.deaf = true;
                return Ok(());
            }
        }
        if last {
            // As `voices` makes them: one voice heard is no turns.
            let turns = crate::diarize::turns_from(&kept.heard.probabilities(), None);
            kept.voices = Some(if turns.iter().any(|t| t.speaker > 0) {
                turns_on_timeline(&kept.map, turns)
            } else {
                Vec::new()
            });
        }
        Ok(())
    }

    /// At the end of the call, `heard` being where the recording stops:
    /// the speaker model goes over what is left of each side, transcribed
    /// or not, and the voices of each are found. Only when the model went
    /// over the call as it went on (`step` with `voices`) and is less than
    /// a few minutes behind: otherwise the transcript finds them, over the
    /// whole call.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finish_voices(
        &mut self,
        model: &mut crate::nemotron::Model,
        mic: &[f32],
        computer: &[f32],
        base: usize,
        heard: usize,
        levels: &[Levels; 2],
        abort: &Abort,
    ) -> Result<(), String> {
        const MOST_BEHIND: usize = 300 * WHISPER_RATE;
        for side in 0..2 {
            if self.deaf {
                return Ok(());
            }
            if let Some((from, track, regions)) =
                self.stretches(side, mic, computer, base, heard, levels)
            {
                let left: usize = regions.iter().map(|r| r.end - r.start).sum();
                if self.sides[side].heard.behind() + left > MOST_BEHIND {
                    return Ok(());
                }
                self.sides[side].glue(&Glued::new(&track, &regions), from);
            }
            self.listen(model, side, true, abort)?;
        }
        Ok(())
    }

    /// How far each side is.
    #[cfg(test)]
    pub(crate) fn summary(&self) -> String {
        let side = |side: &AheadSide| {
            format!(
                "{} words up to {:.0} s",
                side.words.len(),
                side.done as f64 / WHISPER_RATE as f64
            )
        };
        format!(
            "you {}, the other side {}",
            side(&self.sides[0]),
            side(&self.sides[1])
        )
    }

    /// For `staging/live.json`, with the model and the language it was made
    /// with: a transcript made with others does not use it.
    pub(crate) fn to_json(&self, model: &str, language: &str) -> serde_json::Value {
        let side = |side: &AheadSide| {
            serde_json::json!({
                "done": side.done,
                "words": side.words.iter().map(|w| serde_json::json!([
                    w.text, w.start_ms, w.end_ms, w.region, w.onset_ms, w.segment, w.no_speech, w.sure,
                ])).collect::<Vec<_>>(),
                "voices": side.voices.as_ref().map(|turns| turns.iter().map(|t| serde_json::json!([
                    t.start_ms, t.end_ms, t.speaker,
                ])).collect::<Vec<_>>()),
            })
        };
        serde_json::json!({
            "model": model,
            "language": language,
            "detected": self.detected,
            "you": side(&self.sides[0]),
            "remote": side(&self.sides[1]),
        })
    }

    /// Read back from `to_json`, when made with `model` and `language`.
    pub(crate) fn from_json(
        value: &serde_json::Value,
        model: &str,
        language: &str,
    ) -> Option<Ahead> {
        if value["model"] != model || value["language"] != language {
            return None;
        }
        let side = |value: &serde_json::Value| {
            let words = value["words"]
                .as_array()?
                .iter()
                .map(|w| {
                    let int = |i: usize| w[i].as_i64();
                    Some(LocatedWord {
                        text: w[0].as_str()?.to_owned(),
                        start_ms: int(1)?,
                        end_ms: int(2)?,
                        region: usize::try_from(int(3)?).ok()?,
                        onset_ms: int(4)?,
                        segment: usize::try_from(int(5)?).ok()?,
                        no_speech: w[6].as_f64()? as f32,
                        sure: w[7].as_f64()? as f32,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            // Absent: not found during the call.
            let voices = match value.get("voices") {
                None | Some(serde_json::Value::Null) => None,
                Some(turns) => Some(
                    turns
                        .as_array()?
                        .iter()
                        .map(|t| {
                            Some(crate::diarize::Turn {
                                start_ms: t[0].as_i64()?,
                                end_ms: t[1].as_i64()?,
                                speaker: usize::try_from(t[2].as_u64()?).ok()?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                ),
            };
            Some(AheadSide {
                done: usize::try_from(value["done"].as_u64()?).ok()?,
                words,
                voices,
                ..AheadSide::default()
            })
        };
        Some(Ahead {
            sides: [side(&value["you"])?, side(&value["remote"])?],
            detected: value["detected"].as_str().map(str::to_owned),
            deaf: false,
        })
    }
}

/// The GPU whisper runs on: the first dedicated one. whisper.cpp counts the
/// integrated ones too, in the order ggml lists them, and a laptop's own
/// graphics can come first: through Vulkan, an Intel Arc before an NVIDIA
/// card, where whisper took four times longer.
fn gpu_device() -> i32 {
    use whisper_rs::whisper_rs_sys as ggml;
    let mut index = 0;
    // SAFETY: ggml builds its list of devices once, on first use; this only
    // reads it.
    unsafe {
        for i in 0..ggml::ggml_backend_dev_count() {
            match ggml::ggml_backend_dev_type(ggml::ggml_backend_dev_get(i)) {
                ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU => return index,
                ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU => index += 1,
                _ => {}
            }
        }
    }
    0
}

/// What whisper runs on, as the system names it: the GPU `gpu_device`
/// picks, or None on the processor.
pub fn device_name() -> Option<String> {
    use whisper_rs::whisper_rs_sys as ggml;
    if !cfg!(any(feature = "vulkan", feature = "cuda")) {
        return None;
    }
    let mut first = None;
    // SAFETY: as in `gpu_device`; the descriptions are C strings ggml keeps
    // for as long as the process runs.
    unsafe {
        for i in 0..ggml::ggml_backend_dev_count() {
            let device = ggml::ggml_backend_dev_get(i);
            let kind = ggml::ggml_backend_dev_type(device);
            let integrated = kind == ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU;
            if kind != ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU && !integrated {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ggml::ggml_backend_dev_description(device))
                .to_string_lossy()
                .into_owned();
            if !integrated {
                return Some(name);
            }
            first.get_or_insert(name);
        }
    }
    first
}

/// The Vulkan device whisper runs on, as llama.cpp numbers it too: both take
/// ggml's list of devices. None in the other builds.
pub(crate) fn vulkan_device() -> Option<i32> {
    cfg!(feature = "vulkan").then(gpu_device)
}

/// The whisper model for the preview, on the GPU when there is one. With
/// `aligned`, word times are aligned as the transcript after the call needs
/// them, for transcribing the other side as the call goes on (`Ahead`); the
/// preview alone tells no voices apart and does without.
pub(crate) fn load_preview_whisper(model: &Path, aligned: bool) -> Result<WhisperContext, String> {
    whisper_rs::install_logging_hooks();
    let mut params = WhisperContextParameters::default();
    params.use_gpu(cfg!(any(feature = "vulkan", feature = "cuda")));
    params.gpu_device(gpu_device());
    if aligned && let Some(model_preset) = crate::models::dtw_preset() {
        params.dtw_parameters(DtwParameters {
            mode: DtwMode::ModelPreset { model_preset },
            ..Default::default()
        });
    }
    WhisperContext::new_with_params(model, params)
        .map_err(|e| format!("could not load the model {}: {e}", model.display()))
}

// ---------------------------------------------------------------------------
// Transcription

/// Transcribes the meeting. `language` is a whisper code or "auto".
pub fn transcribe(
    mic: &[f32],
    computer: &[f32],
    language: &str,
    events: &Events,
    abort: &Abort,
) -> Result<Transcript, String> {
    transcribe_with(mic, computer, language, None, events, abort)
}

/// `transcribe`, with what of the other side was transcribed during the call:
/// only the rest goes through whisper.
pub fn transcribe_with(
    mic: &[f32],
    computer: &[f32],
    language: &str,
    ahead: Option<&Ahead>,
    events: &Events,
    abort: &Abort,
) -> Result<Transcript, String> {
    let duration_secs = (mic.len().max(computer.len()) / WHISPER_RATE) as i64;
    let empty = |language: &str| Transcript {
        heard: Vec::new(),
        segments: Vec::new(),
        language: if language == "auto" {
            "unknown".into()
        } else {
            language.to_owned()
        },
        duration_secs,
    };
    if is_silent(mic) && is_silent(computer) {
        emit(events, Event::Progress(1.0));
        return Ok(empty(language));
    }
    // Cohere Transcribe 2 when installed (see cohere.rs), whisper otherwise.
    let cohere = crate::cohere::Cohere::for_transcript(language, events, abort);
    if abort.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }

    // Each side goes through whisper on its own: whisper follows one voice at
    // a time, so two people talking at once, or a song under someone, would
    // otherwise lose the quieter one. The side of a line is then its track.
    let (mic, computer) = (level(mic, false), level(computer, true));
    let mic_regions = own_speech_regions(&mic, &computer);
    let computer_regions = speech_regions(&[&computer], computer.len());
    if mic_regions.is_empty() && computer_regions.is_empty() {
        emit(events, Event::Progress(1.0));
        return Ok(empty(language));
    }
    // Several voices on one side are told apart: people sharing your mic, or
    // several people on the other end of the call. On the mic only your own
    // stretches count, so the other side leaking in is not taken for a person
    // in the room.
    // Loading whisper reads and uploads 1.6 GB and barely uses the cores
    // finding the speakers needs, so it happens meanwhile. Not when the model
    // still has to be downloaded: that download shows its own progress.
    let (local, remote, context) = std::thread::scope(|scope| {
        let quiet = async_channel::unbounded().0;
        // Loaded meanwhile when the speakers are found on the CPU. With them
        // on the GPU (WebGPU, Vulkan build), the upload of whisper's model
        // hung once in the app while Nemotron ran; they take 2 to 3 s there,
        // so waiting for them costs little.
        let loading =
            (cohere.is_none() && crate::models::find().is_some() && !cfg!(feature = "vulkan"))
                .then(|| scope.spawn(move || load_whisper(&quiet, abort)));
        // `alone_at_mic = true`: your side is one person, you, however your
        // voice changes as you move or the room's sound mixes in.
        // Found during the call, or now over the whole call.
        let found = |side: usize| ahead.and_then(|a| a.sides[side].voices.clone());
        let local = if crate::models::config_value("alone_at_mic").as_deref() == Some("true") {
            Ok(Vec::new())
        } else if let Some(turns) = found(0) {
            Ok(turns)
        } else {
            voices(&mic, &mic_regions, events, abort)
        };
        let remote = match found(1) {
            Some(turns) => Ok(turns),
            None => voices(&computer, &computer_regions, events, abort),
        };
        let context = match (loading, &cohere) {
            (Some(loading), _) => {
                if !loading.is_finished() {
                    emit(events, Event::Stage("Loading model".into()));
                }
                loading
                    .join()
                    .expect("loading the whisper model panicked")
                    .map(Some)
            }
            (None, Some(_)) => Ok(None),
            (None, None) => load_whisper(events, abort).map(Some),
        };
        (local, remote, context)
    });
    let (local, remote, context) = (local?, remote?, context?);

    let length = |regions: &[Region]| regions.iter().map(|r| r.end - r.start).sum::<usize>();
    // Of each side, only what was not transcribed during the call.
    let left = |regions: &[Region], side: usize| match ahead {
        Some(ahead) => left_after(regions, ahead.sides[side].done),
        None => regions.to_vec(),
    };
    let (mic_left, computer_left) = (left(&mic_regions, 0), left(&computer_regions, 1));
    let total = (length(&mic_left) + length(&computer_left)).max(1) as f64;
    let ahead_side = |side: usize| ahead.map(|a| &a.sides[side]);
    let mut sides = [
        (
            &mic,
            &mic_left,
            Speakers::Side("You", local),
            ahead_side(0),
            length(&mic_regions),
        ),
        (
            &computer,
            &computer_left,
            Speakers::Side("Remote", remote),
            ahead_side(1),
            length(&computer_regions),
        ),
    ];
    // The side with the most sound first: with "auto" its language counts for both.
    sides.sort_by_key(|(_, _, _, _, speech)| std::cmp::Reverse(*speech));
    let mut language = language.to_owned();
    let mut detected = None;
    if language == "auto"
        && let Some(found) = ahead.and_then(|a| a.detected.clone())
    {
        language = found.clone();
        detected = Some(found);
    }
    let mut segments = Vec::new();
    let mut heard = Vec::new();
    let mut done = 0.0;
    for (track, regions, speakers, ahead, _) in &sides {
        let share = length(regions) as f64 / total;
        let engine = match (&cohere, &context) {
            (Some(cohere), _) => Engine::Cohere(cohere),
            (None, Some(context)) => Engine::Whisper(context),
            (None, None) => unreachable!("whisper is loaded unless Cohere does the work"),
        };
        let pass = match ahead {
            Some(ahead) => ahead_pass(
                engine,
                track,
                regions,
                speakers,
                ahead,
                &language,
                (done, done + share),
                events,
                abort,
            ),
            None if regions.is_empty() => continue,
            None => side_pass(
                engine,
                track,
                regions,
                speakers,
                &language,
                (done, done + share),
                false,
                "",
                false,
                events,
                abort,
            ),
        };
        let SidePass {
            lines,
            detected: found,
            heard: words,
        } = pass?;
        if language == "auto"
            && let Some(found) = found
        {
            language = found.clone();
            detected = Some(found);
        }
        segments.extend(lines);
        heard.extend(words);
        done += share;
    }
    emit(events, Event::Progress(1.0));
    Ok(Transcript {
        segments: crate::glossary::apply(interleave(drop_hallucinations(segments))),
        heard,
        language: if language == "auto" {
            detected.unwrap_or_else(|| "unknown".into())
        } else {
            language
        },
        duration_secs,
    })
}

/// Lines whisper writes when there is nothing to hear, from the subtitles it
/// learnt on: a sentence that says only one of these was not said.
const HALLUCINATIONS: [&str; 12] = [
    "sous-titrage société radio-canada",
    "sous-titrage st' 501",
    "sous-titres réalisés par la communauté d'amara.org",
    "sous-titres réalisés para la communauté d'amara.org",
    "sous-titres fait par la communauté d'amara.org",
    "merci d'avoir regardé cette vidéo",
    "merci d'avoir regardé",
    "abonnez-vous",
    "thanks for watching",
    "thank you for watching",
    "subtitles by the amara.org community",
    "please subscribe",
];

pub(crate) fn is_hallucination(text: &str) -> bool {
    let text = text
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
        .replace('’', "'");
    !text.is_empty() && HALLUCINATIONS.iter().any(|h| text == *h)
}

/// The segments without the sentences whisper made up (see `HALLUCINATIONS`),
/// also where one ends a segment of real speech; a segment left empty goes.
fn drop_hallucinations(segments: Vec<Segment>) -> Vec<Segment> {
    segments
        .into_iter()
        .filter_map(|s| {
            let text = without_hallucinations(&s.text);
            (!text.is_empty()).then_some(Segment { text, ..s })
        })
        .collect()
}

fn without_hallucinations(text: &str) -> String {
    // Sentences with their end marks: "Oui. Sous-titrage… Radio-Canada".
    let mut sentences = Vec::new();
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if matches!(c, '.' | '!' | '?' | '…') {
            let end = i + c.len_utf8();
            let rest = &text[end..];
            // A sentence ends where a space or the end follows the mark.
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                sentences.push(&text[start..end]);
                start = end;
            }
        }
    }
    sentences.push(&text[start..]);
    sentences
        .into_iter()
        .map(str::trim)
        .filter(|sentence| !sentence.is_empty() && !is_hallucination(sentence))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The sentences of both sides in the order they were said, joined into
/// paragraphs per speaker. A sentence of yours that repeats what the other
/// side said at the same moment is their voice leaking into your mic, and goes.
fn interleave(mut sentences: Vec<Segment>) -> Vec<Segment> {
    let is_local = |speaker: &str| {
        crate::meeting::side_of(speaker)
            .is_some_and(|(side, _)| side == crate::meeting::DEFAULT_YOU)
    };
    sentences.sort_by_key(|s| s.start_ms);
    let words = |text: &str| -> Vec<String> {
        text.split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|w| !w.is_empty())
            .collect()
    };
    let trigrams = |w: &[String]| -> Vec<String> { w.windows(3).map(|t| t.join(" ")).collect() };
    let is_echo = |mine: &Segment| {
        let own_words = words(&mine.text);
        let near: Vec<Vec<String>> = sentences
            .iter()
            .filter(|s| {
                !is_local(&s.speaker)
                    && s.start_ms < mine.end_ms + 2000
                    && mine.start_ms < s.end_ms + 2000
            })
            .map(|s| words(&s.text))
            .collect();
        let own = trigrams(&own_words);
        if own.is_empty() {
            // A few words: an echo when they come back word for word.
            return !own_words.is_empty()
                && near.iter().any(|theirs| {
                    theirs
                        .windows(own_words.len())
                        .any(|w| w == own_words.as_slice())
                });
        }
        let theirs: std::collections::HashSet<String> =
            near.iter().flat_map(|w| trigrams(w)).collect();
        own.iter().filter(|t| theirs.contains(*t)).count() * 2 >= own.len()
    };
    let keep: Vec<bool> = sentences
        .iter()
        .map(|s| !is_local(&s.speaker) || !is_echo(s))
        .collect();
    let mut out: Vec<Segment> = Vec::new();
    for (sentence, keep) in sentences.into_iter().zip(keep) {
        if !keep {
            continue;
        }
        match out.last_mut() {
            Some(last)
                if last.speaker == sentence.speaker
                    && (sentence.start_ms - last.end_ms < PARAGRAPH_PAUSE_MS
                        || !ends_sentence(&last.text))
                    && sentence.end_ms - last.start_ms < PARAGRAPH_MAX_MS =>
            {
                last.text.push(' ');
                last.text.push_str(&sentence.text);
                last.end_ms = last.end_ms.max(sentence.end_ms);
            }
            _ => out.push(sentence),
        }
    }
    out
}

/// Who is who on one side of a recording: the turns when more than one voice
/// is heard there, nothing when it is one person. A missing speaker model is
/// no reason to fail the transcript; the side then stays one speaker.
///
/// Only the stretches in `regions` are looked at, glued together like for
/// whisper: finding speakers keeps several cores busy for every second it is
/// given, and on the mic most of the call is the other side talking.
fn voices(
    track: &[f32],
    regions: &[Region],
    events: &Events,
    abort: &Abort,
) -> Result<Vec<crate::diarize::Turn>, String> {
    let glued = Glued::new(track, regions);
    if is_silent(&glued.samples) {
        return Ok(Vec::new());
    }
    match crate::diarize::turns(&glued.samples, None, events, abort) {
        Ok(turns) if turns.iter().any(|t| t.speaker > 0) => Ok(glued.turns_on_timeline(turns)),
        Ok(_) => Ok(Vec::new()),
        Err(e) if e == CANCELLED => Err(e),
        Err(e) => {
            crate::warn(format!("telling voices apart: {e}"));
            Ok(Vec::new())
        }
    }
}

/// Transcribes one imported audio file (16 kHz mono) and tells the voices in
/// it apart. `speakers` fixes how many people speak; `None` lets the
/// clustering decide, `Some(1)` skips finding speakers altogether. The lines
/// are labelled "Speaker 1", "Speaker 2", ... in the order they first speak.
pub fn transcribe_single(
    track: &[f32],
    language: &str,
    speakers: Option<usize>,
    events: &Events,
    abort: &Abort,
) -> Result<Transcript, String> {
    let duration_secs = (track.len() / WHISPER_RATE) as i64;
    let empty = || Transcript {
        heard: Vec::new(),
        segments: Vec::new(),
        language: if language == "auto" {
            "unknown".into()
        } else {
            language.to_owned()
        },
        duration_secs,
    };
    if is_silent(track) {
        emit(events, Event::Progress(1.0));
        return Ok(empty());
    }
    let gain = track_gain(track, true);
    let level = mix_with(track, gain, &[], 1.0);
    // On the track as brought up, when it was: on a faint file the raw one
    // stays under the threshold of speech except at its loudest. A loud one
    // turned down would lose its quiet words the same way.
    let regions = speech_regions(&[if gain > 1.0 { &level } else { track }], level.len());
    if regions.is_empty() {
        emit(events, Event::Progress(1.0));
        return Ok(empty());
    }
    // Speakers first, so the live lines can already say who is talking.
    let turns = match speakers {
        Some(1) => crate::diarize::single(track),
        _ => crate::diarize::turns(track, speakers, events, abort)?,
    };
    let speakers = Speakers::Turns(turns);
    whisper_pass(
        &level,
        &regions,
        &speakers,
        language,
        duration_secs,
        events,
        abort,
    )
}

/// The shared part: whisper over the stretches with sound, then the lines.
fn whisper_pass(
    mixed: &[f32],
    regions: &[Region],
    speakers: &Speakers,
    language: &str,
    duration_secs: i64,
    events: &Events,
    abort: &Abort,
) -> Result<Transcript, String> {
    let context = load_whisper(events, abort)?;
    let SidePass {
        lines: segments,
        detected,
        heard,
    } = side_pass(
        Engine::Whisper(&context),
        mixed,
        regions,
        speakers,
        language,
        (0.0, 1.0),
        true,
        "",
        false,
        events,
        abort,
    )?;
    emit(events, Event::Progress(1.0));
    Ok(Transcript {
        segments: crate::glossary::apply(drop_hallucinations(segments)),
        heard,
        language: if language == "auto" {
            detected.unwrap_or_else(|| "unknown".into())
        } else {
            language.to_owned()
        },
        duration_secs,
    })
}

fn load_whisper(events: &Events, abort: &Abort) -> Result<WhisperContext, String> {
    let model = crate::models::ensure(events, abort)?;
    if abort.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    emit(events, Event::Stage("Loading model".into()));
    emit(events, Event::Progress(0.0));
    whisper_rs::install_logging_hooks();
    let mut context_params = WhisperContextParameters::default();
    context_params.use_gpu(cfg!(any(feature = "vulkan", feature = "cuda")));
    context_params.gpu_device(gpu_device());
    // Word times aligned on the attention heads (DTW): the plain token times
    // drift by up to a second, too much to tell where one speaker takes over.
    // A model file of unknown kind gets plain token times.
    if let Some(model_preset) = crate::models::dtw_preset() {
        context_params.dtw_parameters(DtwParameters {
            mode: DtwMode::ModelPreset { model_preset },
            ..Default::default()
        });
    }
    WhisperContext::new_with_params(&model, context_params)
        .map_err(|e| format!("could not load the model {}: {e}", model.display()))
}

/// The engine over the stretches of `track` with sound in them, then the lines.
/// Progress runs from `progress.0` to `progress.1`.
#[allow(clippy::too_many_arguments)]
fn side_pass(
    engine: Engine,
    track: &[f32],
    regions: &[Region],
    speakers: &Speakers,
    language: &str,
    progress: (f64, f64),
    paragraphs: bool,
    earlier: &str,
    fitted: bool,
    events: &Events,
    abort: &Abort,
) -> Result<SidePass, String> {
    let glued = Glued::new(track, regions);
    emit(events, Event::Stage("Transcribing".into()));
    let (words, detected) = run_engine(
        engine, &glued, speakers, language, earlier, fitted, progress, events, abort,
    )?;
    let heard = words
        .iter()
        .map(|w| Heard {
            text: w.text.clone(),
            at_ms: glued.locate(w.start_ms).0,
            sure: w.sure,
        })
        .collect();
    Ok(SidePass {
        lines: phrases(&words, &glued, speakers, track, paragraphs),
        detected,
        heard,
    })
}

/// What turns speech into words: whisper, or Cohere Transcribe 2 where it
/// is installed (see cohere.rs).
#[derive(Clone, Copy)]
pub(crate) enum Engine<'a> {
    Whisper(&'a WhisperContext),
    Cohere(&'a crate::cohere::Cohere),
}

/// The words of `glued`, and the language heard when `language` is "auto".
/// `earlier`, the text just before, and `fitted` (see `run_whisper`) only
/// matter to whisper.
#[allow(clippy::too_many_arguments)]
fn run_engine(
    engine: Engine,
    glued: &Glued,
    speakers: &Speakers,
    language: &str,
    earlier: &str,
    fitted: bool,
    progress: (f64, f64),
    events: &Events,
    abort: &Abort,
) -> Result<(Vec<Word>, Option<String>), String> {
    match engine {
        Engine::Whisper(context) => run_whisper(
            context, glued, speakers, language, earlier, fitted, progress, events, abort,
        ),
        Engine::Cohere(cohere) => {
            let words = run_cohere(cohere, glued, language, progress, events, abort)?;
            // Cohere does not say which language it heard: told from the words.
            let text: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
            let detected = (language == "auto")
                .then(|| guess_language(&text))
                .flatten()
                .map(str::to_owned);
            Ok((words, detected))
        }
    }
}

/// Which of `LANGUAGES` `words` are in, from the short words every text in
/// that language is full of; None when too few of them are there to tell.
fn guess_language(words: &[&str]) -> Option<&'static str> {
    const COMMON: [(&str, &[&str]); 7] = [
        (
            "en",
            &[
                "the", "and", "is", "of", "to", "that", "it", "you", "we", "this",
            ],
        ),
        (
            "nl",
            &[
                "de", "het", "een", "en", "is", "dat", "niet", "ik", "we", "van",
            ],
        ),
        (
            "de",
            &[
                "der", "die", "und", "ist", "das", "nicht", "ich", "wir", "zu", "es",
            ],
        ),
        (
            "fr",
            &[
                "le", "la", "les", "et", "est", "que", "pas", "je", "on", "une",
            ],
        ),
        (
            "es",
            &[
                "el", "la", "los", "y", "es", "que", "no", "en", "una", "por",
            ],
        ),
        (
            "it",
            &[
                "il", "la", "e", "che", "non", "di", "un", "una", "sono", "per",
            ],
        ),
        (
            "pt",
            &["o", "a", "os", "e", "que", "não", "um", "uma", "em", "para"],
        ),
    ];
    let words: Vec<String> = words
        .iter()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .collect();
    let (best, count) = COMMON
        .iter()
        .map(|(code, common)| {
            let n = words
                .iter()
                .filter(|w| common.contains(&w.as_str()))
                .count();
            (*code, n)
        })
        .max_by_key(|(_, n)| *n)?;
    (count >= 20 && count * 10 >= words.len()).then_some(best)
}

/// `run_whisper` with Cohere: the words of `glued`, given a few minutes at a
/// time (cut where two stretches join) so progress shows and Cancel works.
/// A sentence is a segment.
fn run_cohere(
    cohere: &crate::cohere::Cohere,
    glued: &Glued,
    language: &str,
    progress: (f64, f64),
    events: &Events,
    abort: &Abort,
) -> Result<Vec<Word>, String> {
    const PIECE: usize = 300 * WHISPER_RATE;
    let len = glued.samples.len();
    let mut cuts = vec![0];
    for &(offset, _) in &glued.map {
        if offset >= cuts[cuts.len() - 1] + PIECE {
            cuts.push(offset);
        }
    }
    cuts.push(len);
    let mut words = Vec::new();
    let mut segment = 0;
    for pair in cuts.windows(2) {
        if abort.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let (from, to) = (pair[0], pair[1]);
        let base = sample_to_ms(from);
        for word in cohere.words(&glued.samples[from..to], language)? {
            let text = word.text.trim().to_owned();
            if text.is_empty() {
                continue;
            }
            let ends = text.ends_with(['.', '?', '!', '…']);
            words.push(Word {
                text,
                start_ms: base + (f64::from(word.start) * 1000.0).round() as i64,
                end_ms: base + (f64::from(word.end) * 1000.0).round() as i64,
                no_speech: 0.0,
                segment,
                sure: word.sure,
            });
            if ends {
                segment += 1;
            }
        }
        segment += 1;
        let (a, b) = progress;
        emit(
            events,
            Event::Progress(a + (b - a) * to as f64 / len.max(1) as f64),
        );
    }
    drop_repeats(&mut words);
    Ok(words)
}

/// Cohere sometimes loops on a sentence: on 74 minutes of a meeting, one
/// said once came out 10 times in a row. A sentence of 3 words or more that
/// repeats the one before it is dropped.
fn drop_repeats(words: &mut Vec<Word>) {
    let key = |w: &Word| {
        w.text
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let mut kept: Vec<Word> = Vec::with_capacity(words.len());
    let mut previous: Vec<String> = Vec::new();
    for sentence in words.chunk_by(|a, b| a.segment == b.segment) {
        let this: Vec<String> = sentence.iter().map(key).collect();
        if this.len() >= 3 && this == previous {
            continue;
        }
        kept.extend_from_slice(sentence);
        previous = this;
    }
    *words = kept;
}

/// `side_pass` for a side transcribed during the call: the engine over the
/// stretches `left` after it, then the lines of all its words.
#[allow(clippy::too_many_arguments)]
fn ahead_pass(
    engine: Engine,
    track: &[f32],
    left: &[Region],
    speakers: &Speakers,
    ahead: &AheadSide,
    language: &str,
    progress: (f64, f64),
    events: &Events,
    abort: &Abort,
) -> Result<SidePass, String> {
    let mut words = ahead.words.clone();
    let mut detected = None;
    if !left.is_empty() {
        let glued = Glued::new(track, left);
        emit(events, Event::Stage("Transcribing".into()));
        let (new, found) = run_engine(
            engine,
            &glued,
            speakers,
            language,
            &ahead.earlier(),
            false,
            progress,
            events,
            abort,
        )?;
        detected = found;
        let (region, segment) = ahead.next_numbers();
        words.extend(place_words(&new, &glued, region, segment));
    }
    let heard = words
        .iter()
        .map(|w| Heard {
            text: w.text.clone(),
            at_ms: w.start_ms,
            sure: w.sure,
        })
        .collect();
    Ok(SidePass {
        lines: phrases_located(&words, speakers, track, false),
        detected,
        heard,
    })
}

/// What is left of `regions` after sample `done`. A stretch the call's own
/// look ended a little earlier leaves a sliver: under half a second, it is
/// the tail of a word already transcribed.
fn left_after(regions: &[Region], done: usize) -> Vec<Region> {
    regions
        .iter()
        .filter(|r| r.end > done)
        .filter(|r| r.start >= done || r.end - done >= WHISPER_RATE / 2)
        .map(|r| Region {
            start: r.start.max(done),
            onset: r.onset.max(done),
            end: r.end,
        })
        .collect()
}

/// What whisper gives for one side: its lines, the language it detected, and
/// every word with how sure it was of it.
struct SidePass {
    lines: Vec<Segment>,
    detected: Option<String>,
    heard: Vec<Heard>,
}

/// A word with its times in the glued buffer, and how sure whisper was that
/// its segment held speech at all.
#[derive(Clone)]
struct Word {
    text: String,
    start_ms: i64,
    end_ms: i64,
    no_speech: f32,
    /// Index of the whisper segment it came from.
    segment: usize,
    /// The lowest probability whisper gave one of its tokens.
    sure: f32,
}

#[allow(clippy::too_many_arguments)]
fn run_whisper(
    context: &WhisperContext,
    glued: &Glued,
    speakers: &Speakers,
    language: &str,
    earlier: &str,
    fitted: bool,
    progress: (f64, f64),
    events: &Events,
    abort: &Abort,
) -> Result<(Vec<Word>, Option<String>), String> {
    let mut state = context.create_state().map_err(|e| e.to_string())?;
    // Names and jargon whisper would otherwise misspell, carried to every
    // 30-second window: on 74 minutes of a French meeting, 2 work terms
    // misspelled instead of 13 with the first window only.
    // Text heard just before, when whisper gets a call in pieces, goes after
    // it; whisper keeps the end of a prompt that is too long.
    let tail = earlier
        .char_indices()
        .rev()
        .nth(600)
        .map_or(earlier, |(i, _)| &earlier[i..]);
    let prompt = match (crate::glossary::prompt(), tail.trim()) {
        (prompt, "") => prompt,
        (Some(prompt), tail) => Some(format!("{prompt} {tail}")),
        (None, tail) => Some(tail.to_owned()),
    };
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    if let Some(prompt) = &prompt {
        params.set_initial_prompt(prompt);
        params.set_carry_initial_prompt(true);
    }
    // Whisper encodes 30 s windows, silence added to fill them; a few seconds
    // of preview cost as much as 30. `fitted` sizes the window to the audio
    // (50 positions a second, and some to spare), for speed over a little
    // accuracy.
    if fitted {
        // A few window sizes only: the GPU prepares each size once.
        let seconds = glued.samples.len() as f64 / WHISPER_RATE as f64;
        let needed = (seconds * 50.0).ceil() as i32 + 64;
        params.set_audio_ctx(
            [384, 768, 1152, 1500]
                .into_iter()
                .find(|&c| c >= needed)
                .unwrap_or(1500),
        );
        // One second try instead of four when a stretch decodes badly: each
        // costs a whole decode. None at all lets whisper loop on its prompt.
        params.set_temperature_inc(0.5);
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    params.set_n_threads(threads.min(16) as i32);
    params.set_language(Some(language));
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_suppress_blank(true);
    params.set_suppress_nst(true);
    params.set_no_speech_thold(0.6);
    // Word times, so a segment can be split where the speaker changes.
    params.set_token_timestamps(true);
    params.set_split_on_word(true);

    let progress_events = events.clone();
    params.set_progress_callback_safe(move |pct: i32| {
        let pct = f64::from(pct.clamp(0, 100)) / 100.0;
        emit(
            &progress_events,
            Event::Progress(progress.0 + (progress.1 - progress.0) * pct),
        );
    });

    // Live lines for the animation, with the speaker already worked out.
    let segment_events = events.clone();
    let map = glued.map.clone();
    let live_speakers = speakers.clone();
    params.set_segment_callback_safe(move |data: whisper_rs::SegmentCallbackData| {
        let text = data.text.trim();
        if text.is_empty() || is_noise_marker(text) {
            return;
        }
        let (start, _) = locate(&map, data.start_timestamp * 10);
        let (end, _) = locate(&map, data.end_timestamp * 10);
        let speaker = live_speakers.speaker(start, end);
        emit(
            &segment_events,
            Event::Segment(format!("{speaker}: {text}")),
        );
    });

    // Passed as a boxed trait object on purpose: whisper-rs 0.16 casts the user
    // data back to `F`, which only matches what it stored when F is this Box.
    let abort_flag = abort.clone();
    let should_abort: Box<dyn FnMut() -> bool> =
        Box::new(move || abort_flag.load(Ordering::Relaxed));
    params.set_abort_callback_safe::<_, Box<dyn FnMut() -> bool>>(Some(should_abort));

    let result = state.full(params, &glued.samples);
    if abort.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    result.map_err(|e| e.to_string())?;

    let detected = whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(str::to_owned);
    let eot = context.token_eot();
    let mut words: Vec<Word> = Vec::new();
    for (index, segment) in state.as_iter().enumerate() {
        let no_speech = segment.no_speech_probability();
        // Bytes first: a character can be split over two tokens.
        let mut current: Option<(Vec<u8>, i64, i64, f32)> = None;
        let flush = |current: &mut Option<(Vec<u8>, i64, i64, f32)>, words: &mut Vec<Word>| {
            if let Some((bytes, start_ms, end_ms, sure)) = current.take() {
                let text = String::from_utf8_lossy(&bytes).trim().to_owned();
                if !text.is_empty() {
                    words.push(Word {
                        text,
                        start_ms,
                        end_ms,
                        no_speech,
                        segment: index,
                        sure,
                    });
                }
            }
        };
        for i in 0..segment.n_tokens() {
            let Some(token) = segment.get_token(i) else {
                continue;
            };
            if token.token_id() >= eot {
                continue; // timestamps and other special tokens
            }
            let Ok(bytes) = token.to_bytes() else {
                continue;
            };
            let data = token.token_data();
            // DTW gives one moment per token; fall back to the plain times.
            let (t0, t1) = if data.t_dtw >= 0 {
                (data.t_dtw * 10, data.t_dtw * 10)
            } else {
                (data.t0 * 10, data.t1 * 10)
            };
            match current.as_mut() {
                Some((word, _, end, sure)) if !bytes.starts_with(b" ") => {
                    word.extend_from_slice(bytes);
                    *end = t1.max(*end);
                    *sure = sure.min(data.p);
                }
                _ => {
                    flush(&mut current, &mut words);
                    current = Some((bytes.to_vec(), t0, t1, data.p));
                }
            }
        }
        flush(&mut current, &mut words);
    }
    Ok((words, detected))
}

/// A pause longer than this starts a new paragraph, even for the same speaker.
const PARAGRAPH_PAUSE_MS: i64 = 3000;
/// Very long turns are still split, so a line stays a useful place to jump to.
const PARAGRAPH_MAX_MS: i64 = 90_000;

/// A word placed on the recording's timeline: what `phrases` needs of it,
/// kept from one whisper pass to the next when a call is transcribed while
/// it goes on (see `live.rs`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LocatedWord {
    pub(crate) text: String,
    pub(crate) start_ms: i64,
    pub(crate) end_ms: i64,
    /// The stretch of sound it is in, numbered across passes, and where the
    /// sound of that stretch starts.
    pub(crate) region: usize,
    pub(crate) onset_ms: i64,
    /// The whisper segment it came from, numbered across passes.
    pub(crate) segment: usize,
    pub(crate) no_speech: f32,
    pub(crate) sure: f32,
}

/// `words` from whisper over `glued`, on the recording's timeline; stretches
/// and segments numbered from `first_region` and `first_segment`.
fn place_words(
    words: &[Word],
    glued: &Glued,
    first_region: usize,
    first_segment: usize,
) -> Vec<LocatedWord> {
    words
        .iter()
        .map(|word| {
            let (start_ms, region) = glued.locate(word.start_ms);
            let (end_ms, _) = glued.locate(word.end_ms.max(word.start_ms));
            LocatedWord {
                text: word.text.clone(),
                start_ms,
                end_ms,
                region: first_region + region,
                onset_ms: glued
                    .map
                    .get(region)
                    .map_or(start_ms, |(_, r)| sample_to_ms(r.onset)),
                segment: first_segment + word.segment,
                no_speech: word.no_speech,
                sure: word.sure,
            }
        })
        .collect()
}

fn phrases(
    words: &[Word],
    glued: &Glued,
    speakers: &Speakers,
    mixed: &[f32],
    paragraphs: bool,
) -> Vec<Segment> {
    phrases_located(
        &place_words(words, glued, 0, 0),
        speakers,
        mixed,
        paragraphs,
    )
}

/// Groups the words into the lines of the transcript: a new line where the
/// speaker changes, where a sentence ends on another speaker, and at every
/// stretch of silence. `mixed` is the side's levelled track, on the same
/// timeline as the words.
fn phrases_located(
    words: &[LocatedWord],
    speakers: &Speakers,
    mixed: &[f32],
    paragraphs: bool,
) -> Vec<Segment> {
    struct Phrase {
        words: Vec<String>,
        start_ms: i64,
        end_ms: i64,
        region: usize,
        onset_ms: i64,
        no_speech: f32,
        segment: usize,
    }

    // A stock phrase is only suspicious when whisper heard nothing else around it.
    let mut per_segment = std::collections::HashMap::<usize, usize>::new();
    for word in words {
        *per_segment.entry(word.segment).or_default() += 1;
    }

    // First cut at sentence ends and region changes, so each piece has one voice.
    let mut pieces: Vec<Phrase> = Vec::new();
    for word in words {
        let (start, end, region) = (word.start_ms, word.end_ms, word.region);
        let sentence_ended = pieces
            .last()
            .is_some_and(|p| p.words.last().is_some_and(|w| ends_sentence(w)));
        let turn_at_pause = speakers.cuts_at_pauses()
            && pieces.last().is_some_and(|p| {
                start - p.end_ms >= 250
                    && speakers.speaker(p.start_ms, p.end_ms)
                        != speakers.speaker(start, end.max(start))
            });
        match pieces.last_mut() {
            Some(p)
                if p.region == region
                    && p.segment == word.segment
                    && !sentence_ended
                    && !turn_at_pause =>
            {
                p.words.push(word.text.clone());
                p.end_ms = end.max(p.end_ms);
                p.no_speech = p.no_speech.max(word.no_speech);
            }
            _ => pieces.push(Phrase {
                words: vec![word.text.clone()],
                start_ms: start,
                end_ms: end.max(start),
                region,
                onset_ms: word.onset_ms,
                no_speech: word.no_speech,
                segment: word.segment,
            }),
        }
    }

    // The first words of a stretch of sound begin where the sound does; whisper
    // tends to put them at the start of the padding instead.
    let mut previous_region = usize::MAX;
    for piece in &mut pieces {
        if piece.region != previous_region {
            let onset = piece.onset_ms;
            if (piece.start_ms - onset).abs() < 1500 {
                let shift = onset - piece.start_ms;
                piece.start_ms = onset;
                piece.end_ms += shift.max(0);
            }
        }
        previous_region = piece.region;
        // Token times can collapse to nothing; about 250 ms a word is a floor.
        let floor = piece.start_ms + 250 * piece.words.len() as i64;
        piece.end_ms = piece.end_ms.max(floor);
    }

    // A sentence is never split between speakers: a piece that stops without
    // a sentence end is joined to the next one when that follows within a
    // short pause, and the speaker is then chosen for the sentence as a whole.
    let mut sentences: Vec<Phrase> = Vec::new();
    for piece in pieces {
        match sentences.last_mut() {
            Some(previous)
                if !ends_sentence(previous.words.last().map_or("", String::as_str))
                    && piece.start_ms - previous.end_ms < 3000 =>
            {
                previous.words.extend(piece.words);
                previous.end_ms = piece.end_ms.max(previous.end_ms);
                previous.no_speech = previous.no_speech.max(piece.no_speech);
            }
            _ => sentences.push(piece),
        }
    }
    let pieces = sentences;

    // Who said it, then glue neighbours by the same speaker back together.
    let mut segments: Vec<Segment> = Vec::new();
    for piece in pieces {
        let text = piece.words.join(" ");
        let whole = per_segment.get(&piece.segment) == Some(&piece.words.len());
        if is_noise_marker(&text) || is_hallucination(&text, &piece, whole, mixed) {
            continue;
        }
        // The whole piece goes to the speaker it overlaps most.
        let speaker = speakers.speaker(piece.start_ms, piece.end_ms);
        // A new speaker starts where their voice takes over, not where whisper
        // guessed; keep the order of lines intact.
        let mut piece = piece;
        let changed = segments.last().is_none_or(|last| last.speaker != speaker);
        if changed && let Some(start) = speakers.takeover_ms(&speaker, piece.start_ms) {
            let floor = segments.last().map_or(0, |last| last.start_ms + 1);
            piece.start_ms = start.max(floor);
            piece.end_ms = piece.end_ms.max(piece.start_ms + 1);
        }
        // One paragraph per turn: short pauses ("So... Okay. Then...") stay
        // together, a long pause or a very long turn starts a new paragraph.
        match segments.last_mut() {
            Some(last)
                if paragraphs
                    && last.speaker == speaker
                    && (piece.start_ms - last.end_ms < PARAGRAPH_PAUSE_MS
                        || !ends_sentence(&last.text))
                    && piece.end_ms - last.start_ms < PARAGRAPH_MAX_MS =>
            {
                last.text.push(' ');
                last.text.push_str(&text);
                last.end_ms = piece.end_ms;
            }
            _ => segments.push(Segment {
                start_ms: piece.start_ms,
                end_ms: piece.end_ms,
                speaker,
                text,
            }),
        }
    }

    fn is_hallucination(text: &str, piece: &Phrase, whole: bool, mixed: &[f32]) -> bool {
        let span = &mixed[ms_to_sample(piece.start_ms).min(mixed.len())
            ..ms_to_sample(piece.end_ms).min(mixed.len())];
        let level = rms(span);
        if level < 0.004 || piece.no_speech > 0.85 {
            return true; // whisper talking over silence
        }
        // The things whisper says when it hears nothing, from its subtitle diet.
        whole && is_stock_phrase(text) && (piece.no_speech > 0.3 || level < 0.02)
    }

    segments
}

/// Whether `text` ends a sentence: a full stop, question or exclamation mark,
/// possibly followed by a closing quote or bracket.
fn ends_sentence(text: &str) -> bool {
    text.trim_end()
        .trim_end_matches(['"', '\'', ')', '\u{201d}', '\u{2019}'])
        .ends_with(['.', '?', '!', '\u{2026}'])
}

/// "Thank you.", "Bye.", "Thanks for watching!" and friends: what whisper
/// produces for silence or noise, learned from subtitles.
fn is_stock_phrase(text: &str) -> bool {
    const STOCK: &[&str] = &[
        "thank you",
        "thank you very much",
        "thanks",
        "thanks for watching",
        "thank you for watching",
        "bye",
        "bye bye",
        "you",
        "okay",
        "so",
        "subtitles by the amaraorg community",
        "subtitles by",
        "please subscribe",
        "dank je",
        "dank je wel",
        "bedankt",
        "bedankt voor het kijken",
        "ondertiteling",
        "ondertiteld door",
        "tot de volgende keer",
        "vielen dank",
        "untertitel im auftrag des zdf",
        "merci",
    ];
    let normalized: String = text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    STOCK.contains(&normalized.as_str()) || normalized.starts_with("subtitles by")
}

/// "[BLANK_AUDIO]", "(music)", "*applause*" and friends.
fn is_noise_marker(text: &str) -> bool {
    let t = text.trim();
    let wrapped = |open: char, close: char| t.starts_with(open) && t.ends_with(close);
    wrapped('[', ']')
        || wrapped('(', ')')
        || wrapped('*', '*')
        || t.chars().all(|c| !c.is_alphanumeric())
}

// ---------------------------------------------------------------------------
// Output

fn clock(ms: i64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn language_name(code: &str) -> String {
    LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, label)| (*label).to_owned())
        .or_else(|| {
            // "unknown" (nothing was said) is no whisper code; asking whisper
            // about it only prints a warning.
            (code != "unknown")
                .then(|| whisper_rs::get_lang_id(code))
                .flatten()
                .and_then(whisper_rs::get_lang_str_full)
                .map(|full| {
                    let mut chars = full.chars();
                    chars
                        .next()
                        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                        .unwrap_or_default()
                })
        })
        .unwrap_or_else(|| code.to_owned())
}

pub fn to_markdown(title: &str, date: &str, transcript: &Transcript) -> String {
    let mut out = format!("# {title}\n\n");
    out += &format!("- **Date:** {date}\n");
    out += &format!(
        "- **Duration:** {}\n",
        clock(transcript.duration_secs * 1000)
    );
    out += &format!(
        "- **Language:** {}\n\n",
        language_name(&transcript.language)
    );
    out += "## Transcript\n\n";
    if transcript.segments.is_empty() {
        out += "_No speech was recognized._\n";
    }
    for segment in &transcript.segments {
        out += &format!(
            "**[{}] {}:** {}\n\n",
            clock(segment.start_ms),
            segment.speaker,
            segment.text
        );
    }
    out
}

// ---------------------------------------------------------------------------
// CLI

/// `minutes transcribe <mic> <computer> [--language xx]`
pub fn cli(args: &[String]) -> glib::ExitCode {
    let mut files = Vec::new();
    let mut language = "auto".to_owned();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--language" | "-l" => match iter.next() {
                Some(code) => language = code.clone(),
                None => return usage(),
            },
            "--model" | "-m" => match iter.next() {
                Some(name) => crate::models::set_override(name),
                None => return usage(),
            },
            _ => files.push(PathBuf::from(arg)),
        }
    }
    let [mic_path, computer_path] = files.as_slice() else {
        return usage();
    };
    run_cli(|events, abort| {
        let mic = load_track(mic_path)?;
        let computer = load_track(computer_path)?;
        transcribe(&mic, &computer, &language, events, abort).map(|t| markdown_now(&t))
    })
}

/// `minutes transcribe-file <audio> [--speakers N] [--language xx]`
pub fn cli_file(args: &[String]) -> glib::ExitCode {
    let mut files = Vec::new();
    let mut language = "auto".to_owned();
    let mut speakers = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--language" | "-l" => match iter.next() {
                Some(code) => language = code.clone(),
                None => return usage(),
            },
            "--model" | "-m" => match iter.next() {
                Some(name) => crate::models::set_override(name),
                None => return usage(),
            },
            "--speakers" | "-s" => match iter.next().and_then(|n| n.parse::<usize>().ok()) {
                Some(n) if n > 0 => speakers = Some(n),
                _ => return usage(),
            },
            _ => files.push(PathBuf::from(arg)),
        }
    }
    let [path] = files.as_slice() else {
        return usage();
    };
    run_cli(|events, abort| {
        let track = load_track(path)?;
        transcribe_single(&track, &language, speakers, events, abort).map(|t| markdown_now(&t))
    })
}

/// A transcript made from the command line, dated now.
fn markdown_now(transcript: &Transcript) -> String {
    let date = glib::DateTime::now_local()
        .and_then(|t| t.format("%Y-%m-%d %H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default();
    to_markdown("Transcript", &date, transcript)
}

/// Runs a transcription for the command line: progress and live lines on
/// stderr, what `work` gives on stdout.
pub(crate) fn run_cli(
    work: impl FnOnce(&Events, &Abort) -> Result<String, String>,
) -> glib::ExitCode {
    let (tx, rx) = async_channel::unbounded();
    let started = Instant::now();
    let reporter = std::thread::spawn(move || {
        let mut last_stage = String::new();
        while let Ok(event) = rx.recv_blocking() {
            match event {
                Event::Stage(stage) if stage != last_stage => {
                    // Downloads report every percent; show every tenth.
                    let percent = stage
                        .rsplit_once(' ')
                        .and_then(|(_, p)| p.strip_suffix('%'))
                        .and_then(|p| p.parse::<u32>().ok());
                    if percent.is_none_or(|p| p % 10 == 0) {
                        eprintln!("[{:6.1}s] {stage}", started.elapsed().as_secs_f64());
                    }
                    last_stage = stage;
                }
                Event::Segment(text) => eprintln!("  {text}"),
                Event::Finished => break,
                _ => {}
            }
        }
    });

    let abort = Abort::default();
    let result = work(&tx, &abort);
    emit(&tx, Event::Finished);
    let _ = reporter.join();

    match result {
        Ok(output) => {
            print!("{output}");
            eprintln!("Done in {:.1}s", started.elapsed().as_secs_f64());
            glib::ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{APP_NAME}: {message}");
            glib::ExitCode::FAILURE
        }
    }
}

pub(crate) fn usage() -> glib::ExitCode {
    eprintln!(
        "Usage: {APP_NAME} transcribe <mic> <computer> [--language auto|en|nl|...] [--model name]"
    );
    eprintln!(
        "       {APP_NAME} transcribe-file <audio> [--speakers N] [--language auto|en|nl|...] [--model name]"
    );
    eprintln!("       {APP_NAME} write-up <recording folder> [--into folder] [--model name]");
    eprintln!("       {APP_NAME} summarize <meeting folder> [--by local|claude|codex]");
    glib::ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_language_is_told_from_its_short_words() {
        let french = "je pense que la réunion est utile et que les équipes ne sont pas prêtes on verra une autre fois ";
        let english =
            "I think that the meeting is useful and we know it is what you said to them this time ";
        let words = |text: &str| {
            text.repeat(3)
                .split(' ')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let (french, english) = (words(french), words(english));
        fn refs(words: &[String]) -> Vec<&str> {
            words.iter().map(String::as_str).collect()
        }
        assert_eq!(guess_language(&refs(&french)), Some("fr"));
        assert_eq!(guess_language(&refs(&english)), Some("en"));
        // Too little to tell.
        assert_eq!(guess_language(&["le", "chat", "et", "la", "souris"]), None);
    }

    #[test]
    fn a_sentence_looped_on_is_kept_once() {
        let mut words = Vec::new();
        for (segment, sentence) in [
            "Oui.",
            "Oui.",
            "La salle est prête.",
            "la salle est prête.",
            "La salle est prête.",
            "Bon.",
        ]
        .iter()
        .enumerate()
        {
            for word in sentence.split(' ') {
                words.push(Word {
                    text: word.into(),
                    start_ms: 0,
                    end_ms: 0,
                    no_speech: 0.0,
                    segment,
                    sure: 1.0,
                });
            }
        }
        drop_repeats(&mut words);
        let text: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(text.join(" "), "Oui. Oui. La salle est prête. Bon.");
    }

    /// A minute of a side: quiet noise, with a burst of sound every few
    /// seconds, some louder than others; `seed` changes where they fall.
    fn a_side(seed: u32) -> Vec<f32> {
        let mut state = seed.wrapping_mul(2_654_435_761) | 1;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / u32::MAX as f32 - 0.5
        };
        let mut track: Vec<f32> = (0..WHISPER_RATE * 60).map(|_| random() * 0.004).collect();
        let mut at = WHISPER_RATE / 2 + (seed as usize % 7) * WHISPER_RATE / 5;
        let mut loud = 0.05;
        while at + WHISPER_RATE * 2 < track.len() {
            let length = WHISPER_RATE / 2 + (random().abs() * WHISPER_RATE as f32 * 2.0) as usize;
            for (i, x) in track[at..at + length].iter_mut().enumerate() {
                *x += loud * (i as f32 * 0.07).sin();
            }
            loud = if loud > 0.1 { 0.03 } else { loud * 2.0 };
            at += length + WHISPER_RATE + (random().abs() * WHISPER_RATE as f32 * 3.0) as usize;
        }
        track
    }

    fn levels_of(track: &[f32]) -> Levels {
        let mut levels = Levels::default();
        // In uneven pieces, as the recording grows.
        for heard in (0..track.len()).step_by(7_777).chain([track.len()]) {
            levels.update(track, 0, heard);
        }
        levels
    }

    fn ends(regions: &[Region]) -> Vec<(usize, usize)> {
        regions.iter().map(|r| (r.onset, r.end)).collect()
    }

    #[test]
    fn the_preview_finds_what_the_transcript_would() {
        let (mic, computer) = (a_side(1), a_side(2));
        let levels = [levels_of(&mic), levels_of(&computer)];
        let (_, mic_regions, _, computer_regions) = preview_regions(&mic, &computer, 0, &levels);
        let levelled = (level(&mic, false), level(&computer, true));
        assert!(mic_regions.len() > 5);
        assert_eq!(
            ends(&mic_regions),
            ends(&own_speech_regions(&levelled.0, &levelled.1))
        );
        assert_eq!(
            ends(&computer_regions),
            ends(&speech_regions(&[&levelled.1], levelled.1.len()))
        );
    }

    #[test]
    fn looking_at_the_end_of_a_recording_finds_the_same_stretches_there() {
        let (mic, computer) = (a_side(3), a_side(4));
        let levels = [levels_of(&mic), levels_of(&computer)];
        let (_, whole_mic, _, whole_computer) = preview_regions(&mic, &computer, 0, &levels);
        let from = WHISPER_RATE * 31 / FRAME * FRAME;
        let (_, end_mic, _, end_computer) =
            preview_regions(&mic[from..], &computer[from..], from, &levels);
        // Past the first second of the part looked at, the same stretches.
        let past = |regions: &[Region]| {
            let regions: Vec<Region> = regions
                .iter()
                .filter(|r| r.onset >= from + WHISPER_RATE)
                .copied()
                .collect();
            ends(&regions)
        };
        assert!(!past(&whole_mic).is_empty());
        assert_eq!(past(&end_mic), past(&whole_mic));
        assert_eq!(past(&end_computer), past(&whole_computer));
    }

    /// Serves `body` once over HTTP on a local port; returns the URL.
    fn serve_once(body: &'static [u8]) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        });
        format!("http://127.0.0.1:{port}/model.bin")
    }

    #[test]
    fn a_download_is_kept_only_with_the_expected_sha256() {
        let dir = std::env::temp_dir().join(format!("minutes-download-{}", std::process::id()));
        let target = dir.join("model.bin");
        let (events, abort) = (async_channel::unbounded().0, Abort::default());
        // SHA-256 of "abc".
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        download(
            &serve_once(b"abc"),
            &target,
            "test",
            1,
            abc,
            &events,
            &abort,
        )
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"abc");
        std::fs::remove_file(&target).unwrap();

        let refused = download(
            &serve_once(b"abd"),
            &target,
            "test",
            1,
            abc,
            &events,
            &abort,
        );
        assert!(refused.unwrap_err().contains("not the expected file"));
        assert!(!target.exists(), "a refused file must not take its place");
        assert!(!dir.join("model.bin.part").exists(), "nor stay half-way");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sha256_is_written_as_lowercase_hex() {
        use sha2::Digest;
        // The SHA-256 of "abc", from FIPS 180-2.
        assert_eq!(
            hex(&sha2::Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    fn word(text: &str, start_ms: i64, region: usize, segment: usize) -> LocatedWord {
        LocatedWord {
            text: text.into(),
            start_ms,
            end_ms: start_ms + 300,
            region,
            onset_ms: start_ms,
            segment,
            no_speech: 0.01,
            sure: 0.9,
        }
    }

    #[test]
    fn what_was_transcribed_during_the_call_is_read_back_as_it_was() {
        let ahead = Ahead {
            sides: [
                AheadSide {
                    done: 320_000,
                    words: vec![word("Oui.", 900, 0, 0)],
                    // One voice heard.
                    voices: Some(Vec::new()),
                    ..AheadSide::default()
                },
                AheadSide {
                    done: 640_000,
                    words: vec![word("Bonjour", 1200, 0, 0), word("à tous.", 1600, 0, 0)],
                    voices: Some(vec![crate::diarize::Turn {
                        start_ms: 1200,
                        end_ms: 2000,
                        speaker: 1,
                    }]),
                    ..AheadSide::default()
                },
            ],
            detected: Some("fr".into()),
            deaf: false,
        };
        let json = ahead.to_json("large-v3-turbo", "auto");
        let text = json.to_string();
        let back = serde_json::from_str(&text).unwrap();
        assert_eq!(
            Ahead::from_json(&back, "large-v3-turbo", "auto"),
            Some(ahead.clone())
        );
        // Kept before the voices were found during the call: left to the
        // transcript.
        let mut older = back.clone();
        older["remote"].as_object_mut().unwrap().remove("voices");
        let older = Ahead::from_json(&older, "large-v3-turbo", "auto").unwrap();
        assert_eq!(older.sides[1].voices, None);
        assert_eq!(older.sides[0].voices, Some(Vec::new()));
        assert_eq!(ahead.sides[1].next_numbers(), (1, 1));
        assert_eq!(ahead.sides[1].earlier(), "Bonjour à tous.");
        assert_eq!(ahead.needs_from(), 320_000 / FRAME * FRAME);
        // Made with another model or language: the transcript starts over.
        assert_eq!(Ahead::from_json(&back, "small", "auto"), None);
        assert_eq!(Ahead::from_json(&back, "large-v3-turbo", "fr"), None);
    }

    #[test]
    fn after_the_call_only_what_is_left_goes_to_whisper() {
        let at = |secs: f64| (secs * WHISPER_RATE as f64) as usize;
        let region = |start: f64, end: f64| Region {
            start: at(start),
            onset: at(start),
            end: at(end),
        };
        let regions = [
            region(1.0, 4.0),
            region(5.0, 10.2),
            region(11.0, 13.0),
            region(14.0, 18.0),
        ];
        let left = left_after(&regions, at(10.0));
        // The sliver past 10 s is the end of a word already heard.
        assert_eq!(
            left.iter().map(|r| (r.start, r.end)).collect::<Vec<_>>(),
            vec![(at(11.0), at(13.0)), (at(14.0), at(18.0))]
        );
        let left = left_after(&regions, at(12.0));
        assert_eq!(left[0].start, at(12.0));
        assert_eq!(left.len(), 2);
    }

    /// A recorded call transcribed as the app does it with `Ahead`: the other
    /// side as the call goes on, then the rest after Stop, against the
    /// transcript made after the call only.
    /// `MINUTES_AHEAD_MIC=mic.ogg MINUTES_AHEAD_COMPUTER=computer.ogg cargo test --release -- --ignored --nocapture ahead_saves_the_wait`
    #[test]
    #[ignore]
    fn ahead_saves_the_wait() {
        let (Ok(mic), Ok(computer)) = (
            std::env::var("MINUTES_AHEAD_MIC"),
            std::env::var("MINUTES_AHEAD_COMPUTER"),
        ) else {
            return;
        };
        let language = std::env::var("MINUTES_AHEAD_LANGUAGE").unwrap_or_else(|_| "fr".into());
        let mic = load_track(Path::new(&mic)).unwrap();
        let computer = load_track(Path::new(&computer)).unwrap();
        let (events, abort) = (async_channel::unbounded().0, Abort::default());

        // Cohere with MINUTES_ENGINE=cohere, as the app with it installed.
        crate::cohere::tune();
        let cohere = crate::cohere::Cohere::for_preview(&language);
        let context = cohere
            .is_none()
            .then(|| load_preview_whisper(&crate::models::find().unwrap(), true).unwrap());
        let engine = match (&cohere, &context) {
            (Some(cohere), _) => Engine::Cohere(cohere),
            (None, Some(context)) => Engine::Whisper(context),
            (None, None) => unreachable!(),
        };
        let mut ahead = Ahead::default();
        // The voices too, as the app finds them during the call, unless
        // MINUTES_AHEAD_VOICES=after.
        let mut voices = (std::env::var("MINUTES_AHEAD_VOICES").as_deref() != Ok("after"))
            .then(crate::nemotron::present)
            .flatten()
            .map(|path| crate::nemotron::Model::load(&path).unwrap());
        let mut levels = [Levels::default(), Levels::default()];
        let (mut heard, mut during, mut passes) = (0, 0.0, 0);
        let length = mic.len().min(computer.len());
        while heard < length {
            heard = (heard + WHISPER_RATE).min(length);
            levels[0].update(&mic, 0, heard);
            levels[1].update(&computer, 0, heard);
            if heard % (5 * WHISPER_RATE) == 0 {
                let started = Instant::now();
                if ahead
                    .step(
                        engine,
                        voices.as_mut(),
                        &mic,
                        &computer,
                        0,
                        heard,
                        &levels,
                        &language,
                        &abort,
                    )
                    .unwrap()
                {
                    during += started.elapsed().as_secs_f64();
                    passes += 1;
                }
            }
        }
        if let Some(model) = voices.as_mut() {
            let started = Instant::now();
            ahead
                .finish_voices(model, &mic, &computer, 0, length, &levels, &abort)
                .unwrap();
            let count = |side: &AheadSide| {
                side.voices
                    .as_ref()
                    .map(|v| v.iter().map(|t| t.speaker + 1).max().unwrap_or(1))
            };
            println!(
                "voices finished {:.1} s after Stop: you {:?}, the other side {:?}",
                started.elapsed().as_secs_f64(),
                count(&ahead.sides[0]),
                count(&ahead.sides[1])
            );
        }
        drop((context, cohere, voices));

        let words = |transcript: &Transcript| -> Vec<String> {
            transcript
                .segments
                .iter()
                .flat_map(|l| l.text.split_whitespace())
                .map(|w| {
                    w.trim_matches(|c: char| !c.is_alphanumeric())
                        .to_lowercase()
                })
                .filter(|w| !w.is_empty())
                .collect()
        };
        let started = Instant::now();
        let with =
            transcribe_with(&mic, &computer, &language, Some(&ahead), &events, &abort).unwrap();
        let with_secs = started.elapsed().as_secs_f64();
        let started = Instant::now();
        let after = transcribe(&mic, &computer, &language, &events, &abort).unwrap();
        let after_secs = started.elapsed().as_secs_f64();
        let (a, b) = (words(&after), words(&with));
        let mut previous: Vec<u32> = (0..=b.len() as u32).collect();
        for (i, x) in a.iter().enumerate() {
            let mut current = vec![i as u32 + 1];
            for (j, y) in b.iter().enumerate() {
                current.push(
                    (previous[j + 1] + 1)
                        .min(current[j] + 1)
                        .min(previous[j] + u32::from(x != y)),
                );
            }
            previous = current;
        }
        println!(
            "{:.0} min, {passes} passes during the call ({during:.0} s of the engine); \
             after Stop {with_secs:.1} s instead of {after_secs:.1} s; \
             {} lines instead of {}, words that differ {:.1} %",
            computer.len() as f64 / WHISPER_RATE as f64 / 60.0,
            with.segments.len(),
            after.segments.len(),
            previous[b.len()] as f64 * 100.0 / a.len().max(1) as f64,
        );
        if let Ok(out) = std::env::var("MINUTES_AHEAD_OUT") {
            std::fs::write(format!("{out}.ahead.md"), to_markdown("ahead", "", &with)).unwrap();
            std::fs::write(format!("{out}.after.md"), to_markdown("after", "", &after)).unwrap();
        }
    }

    #[test]
    fn faint_speech_is_brought_up_and_a_flat_hiss_is_not() {
        let tone = |amplitude: f32, seconds: usize| -> Vec<f32> {
            (0..WHISPER_RATE * seconds)
                .map(|i| amplitude * (i as f32 * 0.05).sin())
                .collect()
        };
        // A faint voice, words peaking at 0.004 (-48 dB), pauses twenty times
        // quieter: under the level the old rule boosted.
        let mut faint = Vec::new();
        for _ in 0..5 {
            faint.extend(tone(0.004, 1));
            faint.extend(tone(0.0002, 1));
        }
        let (level, floor) = active_level(&faint);
        let gain = gain_for(level, floor, is_silent(&faint), true);
        assert!(gain > 30.0, "faint speech brought up: {gain}");
        // A hiss as faint and as steady: left alone.
        let hiss = tone(0.004, 10);
        let (level, floor) = active_level(&hiss);
        assert_eq!(gain_for(level, floor, is_silent(&hiss), true), 1.0);
        // Your microphone is not brought up that far.
        let (level, floor) = active_level(&faint);
        assert_eq!(gain_for(level, floor, is_silent(&faint), false), 1.0);
        // A muted microphone writes zeros: they are not the floor.
        let mut muted = vec![0.0; WHISPER_RATE * 9];
        muted.extend(tone(0.0015, 1));
        assert_eq!(active_level(&muted).1, active_level(&tone(0.0015, 1)).1);
    }

    #[test]
    fn whispers_subtitle_credits_are_not_speech() {
        assert!(is_hallucination("Sous-titrage Société Radio-Canada"));
        assert!(is_hallucination(
            " Sous-titres réalisés par la communauté d’Amara.org "
        ));
        assert!(is_hallucination("Thanks for watching!"));
        // Said in a sentence, it was said.
        assert!(!is_hallucination(
            "Merci d'avoir regardé le devis, on en reparle demain."
        ));
        assert!(!is_hallucination("Oui."));
    }

    #[test]
    fn subtitle_credits_go_also_at_the_end_of_real_speech() {
        let segment = |text: &str| Segment {
            start_ms: 0,
            end_ms: 1000,
            speaker: "Remote".into(),
            text: text.into(),
        };
        let kept = drop_hallucinations(vec![
            segment("Bonne soirée à tous. Sous-titrage Société Radio-Canada"),
            segment("Merci d'avoir regardé."),
            segment("Le budget 2.5 est voté. Merci d'avoir regardé le devis !"),
        ]);
        let texts: Vec<&str> = kept.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Bonne soirée à tous.",
                "Le budget 2.5 est voté. Merci d'avoir regardé le devis !"
            ]
        );
    }

    #[test]
    fn downsampling_in_pieces_gives_the_same_samples() {
        let input: Vec<f32> = (0..48_000)
            .map(|i| ((i as f32) * 0.013).sin() * 0.5)
            .collect();
        let whole = downsample(&input, 3);
        let mut pieces = Downsampler::new();
        let mut out = Vec::new();
        for chunk in input.chunks(4_801) {
            out.extend(pieces.push(chunk));
        }
        // All but the last samples, which wait for more input.
        assert!(
            whole.len() - out.len() <= Downsampler::CONTEXT / 3 + 1,
            "{} of {}",
            out.len(),
            whole.len()
        );
        for (i, (a, b)) in out.iter().zip(&whole).enumerate() {
            assert!((a - b).abs() < 1e-6, "sample {i}: {a} against {b}");
        }
    }

    #[test]
    fn speaker_turns_go_back_to_the_real_timeline() {
        let s = |secs: f64| (secs * WHISPER_RATE as f64) as usize;
        let track = vec![0.0; s(20.0)];
        let regions = [
            Region {
                start: s(2.0),
                onset: s(2.0),
                end: s(4.0),
            },
            Region {
                start: s(10.0),
                onset: s(10.0),
                end: s(13.0),
            },
        ];
        let glued = Glued::new(&track, &regions);
        let turn = |start_ms, end_ms, speaker| crate::diarize::Turn {
            start_ms,
            end_ms,
            speaker,
        };
        // The second region starts 2 s + 0.7 s of gap into the glued buffer.
        assert_eq!(
            glued.turns_on_timeline(vec![turn(500, 1500, 0), turn(2700, 5700, 1)]),
            vec![turn(2500, 3500, 0), turn(10_000, 13_000, 1)]
        );
    }

    fn line(start_ms: i64, speaker: &str, text: &str) -> Segment {
        Segment {
            start_ms,
            end_ms: start_ms + 2000,
            speaker: speaker.into(),
            text: text.into(),
        }
    }

    #[test]
    fn both_sides_come_back_in_the_order_they_spoke() {
        let out = interleave(vec![
            line(0, "Remote", "Thanks, I can start with the release."),
            line(5000, "Remote", "So the beta went out on Monday."),
            line(2500, "You", "Sure, go ahead."),
        ]);
        let order: Vec<&str> = out.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            order,
            [
                "Thanks, I can start with the release.",
                "Sure, go ahead.",
                "So the beta went out on Monday."
            ]
        );
    }

    #[test]
    fn the_other_side_leaking_into_the_mic_is_dropped() {
        let out = interleave(vec![
            line(
                0,
                "Remote 1",
                "The review is still pending after four days.",
            ),
            line(300, "You", "review is still pending after four"),
            line(9000, "Remote 1", "Sounds good."),
            line(9100, "You", "Sounds good."),
            // The same words much later are yours.
            line(30_000, "You", "The review is still pending, I see."),
        ]);
        let yours: Vec<&str> = out
            .iter()
            .filter(|s| s.speaker == "You")
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(yours, ["The review is still pending, I see."]);
    }
}
