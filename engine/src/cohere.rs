//! Cohere Transcribe 2 Nano through CrispASR, in place of whisper for the
//! transcript and the preview: on 2.5 h of French meetings, 3 to 4 times
//! faster for the whole transcript, with as many work terms right.
//!
//! Used when CrispASR is installed (`install.sh` builds it with the GPU
//! builds), for the languages the model knows, unless `engine = "whisper"`
//! in the config or `MINUTES_ENGINE=whisper`. The model (504 MB) is
//! downloaded with the first transcript.
//!
//! CrispASR carries its own copy of ggml, newer than whisper.cpp's. Linked
//! into the binary, one of the two would answer the other's calls; opened
//! with dlopen, its symbols stay out of the binary's way.
//!
//! - `MINUTES_CRISPASR_LIB`: path to `libcrispasr.so`, in place of the
//!   installed one
//! - `MINUTES_COHERE_MODEL`: path to the GGUF, in place of the downloaded one

use std::ffi::{CStr, CString, c_char, c_float, c_int, c_void};
use std::path::{Path, PathBuf};

use crate::transcribe::{Abort, Event, Events, Region, Segment, WHISPER_RATE};

/// What the model handles; anything else stays with whisper.
const LANGUAGES: [&str; 14] = [
    "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

#[repr(C)]
struct Params {
    n_threads: c_int,
    verbosity: c_int,
    use_gpu: bool,
    max_new_tokens: c_int,
    word_timestamps: bool,
    timestamp_mode: c_int,
    beam_size: c_int,
}

#[repr(C)]
struct RawWord {
    text: *mut c_char,
    t0: c_float,
    t1: c_float,
}

#[repr(C)]
struct RawResult {
    text: *mut c_char,
    language: [c_char; 16],
    n_tokens: c_int,
    tokens: *mut i32,
    token_logprobs: *mut c_float,
    n_words: c_int,
    words: *mut RawWord,
    align_error: *mut c_char,
}

type DefaultParams = unsafe extern "C" fn() -> Params;
type Init = unsafe extern "C" fn(*const c_char, Params) -> *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);
type Transcribe = unsafe extern "C" fn(
    *mut c_void,
    *const f32,
    c_int,
    *const c_char,
    *const c_char,
) -> *mut RawResult;
type ResultFree = unsafe extern "C" fn(*mut RawResult);
type SetHotwords = unsafe extern "C" fn(*mut c_void, *const *const c_char, c_int, c_float);
type TokenText = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;

/// The bonus added to the score of the first token of a word to favour;
/// the tokens that go on with a word begun get twice as much. On 74 minutes
/// of a French meeting with 29 words to favour, the words written right went
/// from 113 to 126, and 2 were written where whisper heard something else;
/// a bonus of 3 made the model loop on a few words.
const HOTWORD_BOOST: f32 = 2.0;

/// Speed settings of CrispASR's Cohere, read when the model loads: 8 pieces
/// of 35 s decoded side by side, its graphs kept from one piece to the next,
/// and a faster convolution. 10 minutes of a meeting on an RTX 2050: 16 s
/// without, 9.5 s with.
const TUNING: [(&str, &str); 3] = [
    ("CRISPASR_COHERE_V2_BATCH", "8"),
    ("CRISPASR_COHERE_V2_GRAPH_CACHE", "1"),
    ("CRISPASR_COHERE_V2_DIRECT_CONV", "1"),
];

/// Sets `TUNING` in the environment, where not set already. Call it before
/// any other thread starts: changing the environment races their reads.
pub fn tune() {
    for (name, value) in TUNING {
        if std::env::var_os(name).is_none() {
            // SAFETY: called at the start of main, before other threads.
            unsafe { std::env::set_var(name, value) };
        }
    }
}

/// Whether Cohere is wanted: unless the config or the environment asks
/// for whisper. The tests keep to whisper unless `MINUTES_ENGINE=cohere`.
fn wanted() -> bool {
    match std::env::var("MINUTES_ENGINE") {
        Ok(engine) => engine.trim() == "cohere",
        Err(_) if cfg!(test) => false,
        Err(_) => crate::models::config_value("engine").is_none_or(|e| e.trim() != "whisper"),
    }
}

/// The model a transcript is made with: Cohere's, or whisper's.
pub(crate) fn model_name(cohere: bool) -> String {
    if cohere {
        COHERE_NAME.to_owned()
    } else {
        crate::models::configured()
    }
}

/// The model a transcript in `language` is made with now.
pub(crate) fn model_for(language: &str) -> String {
    model_name(Cohere::ready_for(language))
}

const COHERE_NAME: &str = "cohere-transcribe-2-nano-q8_0";

/// Whether CrispASR is installed, so Cohere can be chosen.
pub fn installed() -> bool {
    library().is_some()
}

/// Whether Cohere writes the transcripts when it is installed.
pub fn enabled() -> bool {
    wanted()
}

/// Cohere, or whisper, for the transcripts from now on.
pub fn set_enabled(on: bool) -> std::io::Result<()> {
    crate::models::set_config("engine", if on { "cohere" } else { "whisper" })
}

/// The installed CrispASR: `MINUTES_CRISPASR_LIB`, else next to the binary
/// as `install.sh` puts it, else in ~/.local.
fn library() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MINUTES_CRISPASR_LIB") {
        return Some(PathBuf::from(path));
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("../lib/minutes")));
    beside
        .into_iter()
        .chain([glib::home_dir().join(".local/lib/minutes")])
        .map(|dir| dir.join("crispasr/libcrispasr.so"))
        .find(|path| path.is_file())
}

/// A word and where it is, in seconds from the start of the samples given.
#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    pub start: f32,
    pub end: f32,
    /// The lowest probability the model gave one of its tokens; 1 when
    /// this CrispASR does not tell.
    pub sure: f32,
}

pub struct Cohere {
    context: *mut c_void,
    transcribe: Transcribe,
    result_free: ResultFree,
    free: Free,
    /// Only in a CrispASR with words to favour.
    set_hotwords: Option<SetHotwords>,
    token_text: Option<TokenText>,
    // Last, so the functions above are gone only after Drop has used them.
    _library: libloading::Library,
}

impl Cohere {
    /// Whether `for_preview` would give the model, without loading it.
    pub(crate) fn ready_for(language: &str) -> bool {
        wanted()
            && Self::handles(language)
            && library().is_some()
            && crate::models::cohere().is_some()
    }

    /// For the preview of a call in `language`: the model when Cohere is
    /// wanted, installed and already downloaded, with the config's words to
    /// favour. None leaves the preview to whisper.
    pub(crate) fn for_preview(language: &str) -> Option<Self> {
        if !wanted() || !Self::handles(language) {
            return None;
        }
        let (library, model) = (library()?, crate::models::cohere()?);
        Self::ready(Self::load(&library, &model))
    }

    /// For the transcript of a recording in `language`: the model when Cohere
    /// is wanted and installed, downloaded first when needed. None leaves the
    /// transcript to whisper.
    pub(crate) fn for_transcript(language: &str, events: &Events, abort: &Abort) -> Option<Self> {
        if !wanted() || !Self::handles(language) {
            return None;
        }
        let library = library()?;
        let model = match crate::models::ensure_cohere(events, abort) {
            Ok(model) => model,
            Err(e) => {
                crate::warn(format!("whisper instead of Cohere: {e}"));
                return None;
            }
        };
        crate::transcribe::emit(events, Event::Stage("Loading model".into()));
        Self::ready(Self::load(&library, &model))
    }

    fn ready(loaded: Result<Self, String>) -> Option<Self> {
        match loaded {
            Ok(cohere) => {
                cohere.favour(&crate::glossary::words());
                Some(cohere)
            }
            Err(e) => {
                crate::warn(format!("whisper instead of Cohere: {e}"));
                None
            }
        }
    }

    pub fn load(library: &Path, model: &Path) -> Result<Self, String> {
        // SAFETY: libcrispasr runs no code on load that Minutes depends on;
        // the symbols below are the C functions of cohere_v2.h, with the
        // signatures declared above.
        unsafe {
            let lib = libloading::Library::new(library)
                .map_err(|e| format!("could not open {}: {e}", library.display()))?;
            let symbol =
                |name: &[u8]| format!("{} in {}", String::from_utf8_lossy(name), library.display());
            let default_params: DefaultParams = *lib
                .get::<DefaultParams>(b"cohere_v2_context_default_params")
                .map_err(|_| symbol(b"no cohere_v2_context_default_params"))?;
            let init: Init = *lib
                .get::<Init>(b"cohere_v2_init_from_file")
                .map_err(|_| symbol(b"no cohere_v2_init_from_file"))?;
            let free: Free = *lib
                .get::<Free>(b"cohere_v2_free")
                .map_err(|_| symbol(b"no cohere_v2_free"))?;
            let transcribe: Transcribe = *lib
                .get::<Transcribe>(b"cohere_v2_transcribe_ex")
                .map_err(|_| symbol(b"no cohere_v2_transcribe_ex"))?;
            let result_free: ResultFree = *lib
                .get::<ResultFree>(b"cohere_v2_result_free")
                .map_err(|_| symbol(b"no cohere_v2_result_free"))?;
            let set_hotwords = lib
                .get::<SetHotwords>(b"cohere_v2_set_hotwords")
                .ok()
                .map(|f| *f);
            let token_text = lib
                .get::<TokenText>(b"cohere_v2_token_text")
                .ok()
                .map(|f| *f);
            let mut params = default_params();
            params.n_threads = 4;
            params.verbosity = 0;
            params.use_gpu = true;
            params.word_timestamps = true;
            let path = CString::new(model.as_os_str().as_encoded_bytes())
                .map_err(|_| "a model path with a NUL in it".to_owned())?;
            let context = init(path.as_ptr(), params);
            if context.is_null() {
                return Err(format!("could not load the model {}", model.display()));
            }
            Ok(Self {
                context,
                transcribe,
                result_free,
                free,
                set_hotwords,
                token_text,
                _library: lib,
            })
        }
    }

    /// Words to favour from now on, in place of whisper's prompt: the
    /// tokens that start one, and those that go on with one begun, get a
    /// bonus at each step. False when this CrispASR cannot.
    pub fn favour(&self, words: &[String]) -> bool {
        let Some(set_hotwords) = self.set_hotwords else {
            return false;
        };
        let list: Vec<CString> = words
            .iter()
            .filter_map(|w| CString::new(w.trim()).ok())
            .filter(|w| !w.is_empty())
            .collect();
        let pointers: Vec<*const c_char> = list.iter().map(|w| w.as_ptr()).collect();
        let Ok(n) = c_int::try_from(pointers.len()) else {
            return false;
        };
        // SAFETY: the context is alive; the words are read during the call.
        unsafe { set_hotwords(self.context, pointers.as_ptr(), n, HOTWORD_BOOST) };
        true
    }

    pub fn handles(language: &str) -> bool {
        language == "auto" || LANGUAGES.contains(&language)
    }

    /// The words in `samples` (16 kHz mono), clean of fillers and false
    /// starts. Digital silence gives none: on a stretch of exact zeros the
    /// model talks on in a loop, where the reference implementation is
    /// silent.
    pub fn words(&self, samples: &[f32], language: &str) -> Result<Vec<Word>, String> {
        if samples.iter().all(|&s| s == 0.0) {
            return Ok(Vec::new());
        }
        let language = CString::new(if language == "auto" { "auto" } else { language })
            .map_err(|_| "a language with a NUL in it".to_owned())?;
        let n = c_int::try_from(samples.len()).map_err(|_| "too long a stretch".to_owned())?;
        // SAFETY: the context is alive until Drop; the result is read, then
        // freed once, by the library that made it.
        unsafe {
            let result = (self.transcribe)(
                self.context,
                samples.as_ptr(),
                n,
                language.as_ptr(),
                c"clean".as_ptr(),
            );
            if result.is_null() {
                return Err("the model gave no result".into());
            }
            let raw = &*result;
            let mut words: Vec<Word> = if raw.words.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(raw.words, raw.n_words.max(0) as usize)
                    .iter()
                    .filter(|w| !w.text.is_null())
                    .map(|w| Word {
                        text: CStr::from_ptr(w.text).to_string_lossy().into_owned(),
                        start: w.t0,
                        end: w.t1,
                        sure: 1.0,
                    })
                    .collect()
            };
            if let Some(token_text) = self.token_text
                && !raw.tokens.is_null()
                && !raw.token_logprobs.is_null()
            {
                let n = raw.n_tokens.max(0) as usize;
                let tokens: Vec<(String, f32)> = std::slice::from_raw_parts(raw.tokens, n)
                    .iter()
                    .zip(std::slice::from_raw_parts(raw.token_logprobs, n))
                    .map(|(&id, &logprob)| {
                        let text = token_text(self.context, id);
                        let text = if text.is_null() {
                            String::new()
                        } else {
                            CStr::from_ptr(text).to_string_lossy().into_owned()
                        };
                        (text, logprob.exp())
                    })
                    .collect();
                mark_sure(&mut words, &tokens);
            }
            (self.result_free)(result);
            Ok(words)
        }
    }
}

/// Gives each word the lowest probability of the tokens it is written
/// with. The words and the tokens spell the same text, so their letters and
/// digits are matched one by one; where they part, the words left keep 1.
fn mark_sure(words: &mut [Word], tokens: &[(String, f32)]) {
    let mut letters = tokens.iter().flat_map(|(text, p)| {
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .map(move |c| (c, *p))
    });
    for word in words {
        let mut sure = 1.0f32;
        for c in word
            .text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
        {
            match letters.next() {
                Some((t, p)) if t == c => sure = sure.min(p),
                _ => return,
            }
        }
        word.sure = sure;
    }
}

impl Cohere {
    /// For the preview, like `preview_pass`: the lines of some stretches of
    /// one side, all given to `label`, cut at the end of each sentence.
    /// `track` starts at sample `from` of the recording; the stretches and
    /// the lines are on the recording's timeline.
    pub(crate) fn preview_lines(
        &self,
        track: &[f32],
        from: usize,
        regions: &[Region],
        label: &str,
        language: &str,
    ) -> Result<Vec<Segment>, String> {
        let mut lines = Vec::new();
        for region in regions {
            let samples = &track[region.start - from..region.end - from];
            let base = region.start as f64 / WHISPER_RATE as f64;
            let ms = |secs: f32| ((base + f64::from(secs)) * 1000.0).round() as i64;
            let mut line: Option<Segment> = None;
            for word in self.words(samples, language)? {
                let current = line.get_or_insert_with(|| Segment {
                    start_ms: ms(word.start),
                    end_ms: ms(word.end),
                    speaker: label.to_owned(),
                    text: String::new(),
                });
                if !current.text.is_empty() {
                    current.text.push(' ');
                }
                current.text.push_str(&word.text);
                current.end_ms = ms(word.end);
                if word.text.ends_with(['.', '?', '!', '…']) {
                    lines.extend(line.take());
                }
            }
            lines.extend(line);
        }
        Ok(lines)
    }
}

impl Drop for Cohere {
    fn drop(&mut self) {
        // SAFETY: made by init, freed once.
        unsafe { (self.free)(self.context) }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cohere, Word, mark_sure};

    /// The words to check after a recording, and how sure the model was of
    /// what it heard, to compare Cohere's token probabilities with whisper's.
    ///
    /// MINUTES_ENGINE=cohere|whisper MINUTES_TEST_MIC=mic.wav MINUTES_TEST_COMPUTER=computer.wav \
    ///   cargo test --release --features vulkan -p minutes-engine words_to_check -- --ignored --nocapture
    #[test]
    #[ignore = "needs a recording, and CrispASR for Cohere"]
    fn words_to_check() {
        let track = |var: &str| {
            crate::transcribe::load_track(std::path::Path::new(&std::env::var(var).unwrap()))
                .unwrap()
        };
        let (mic, computer) = (track("MINUTES_TEST_MIC"), track("MINUTES_TEST_COMPUTER"));
        let (events, abort) = (async_channel::unbounded().0, std::sync::Arc::default());
        let transcript =
            crate::transcribe::transcribe(&mic, &computer, "fr", &events, &abort).unwrap();
        let heard = &transcript.heard;
        let below = |p: f32| heard.iter().filter(|w| w.sure < p).count() as f64;
        println!(
            "{} words, {:.1} % below 0.5, {:.1} % below 0.9",
            heard.len(),
            100.0 * below(0.5) / heard.len() as f64,
            100.0 * below(0.9) / heard.len() as f64
        );
        let doubts = crate::review::doubts(
            &transcript.segments,
            heard,
            crate::review::unknown_words(&transcript.language),
            &crate::models::settled_words(),
        );
        for d in doubts {
            println!("{:.2} {:?} x{}", d.sure, d.spellings, d.count);
        }
    }

    #[test]
    fn a_word_is_as_sure_as_its_least_sure_token() {
        let word = |text: &str| Word {
            text: text.into(),
            start: 0.0,
            end: 0.0,
            sure: 1.0,
        };
        let mut words = vec![word("Bonjour,"), word("Kubernetes."), word("Merci")];
        let tokens: Vec<(String, f32)> = [
            ("▁Bon", 0.9),
            ("jour", 0.8),
            (",", 0.1),
            ("▁Ku", 0.6),
            ("ber", 0.3),
            ("netes", 0.95),
            (".", 0.99),
            ("▁Merci", 0.7),
        ]
        .into_iter()
        .map(|(t, p)| (t.to_owned(), p))
        .collect();
        mark_sure(&mut words, &tokens);
        let sure: Vec<f32> = words.iter().map(|w| w.sure).collect();
        // The comma's token does not count: it is not in a word's letters.
        assert_eq!(sure, [0.8, 0.3, 0.7]);
        // Tokens that spell something else: the words left stay sure.
        let mut words = vec![word("un"), word("deux")];
        mark_sure(&mut words, &[("▁un".into(), 0.5), ("▁trois".into(), 0.2)]);
        assert_eq!(words.iter().map(|w| w.sure).collect::<Vec<_>>(), [0.5, 1.0]);
    }
    use crate::transcribe::{Region, WHISPER_RATE, load_preview_whisper, load_track, preview_pass};
    use std::time::{Duration, Instant};

    /// Whisper and Cohere in one process, each with its own ggml: whisper
    /// before, Cohere on 10 s pieces, whisper again once Cohere is freed.
    ///
    /// MINUTES_TEST_WAV=speech.wav \
    ///   cargo test --release --features vulkan -p minutes-engine cohere -- --ignored --nocapture
    #[test]
    #[ignore = "needs libcrispasr, the model and a recording"]
    fn cohere_and_whisper_share_a_process() {
        let wav = std::env::var("MINUTES_TEST_WAV").expect("MINUTES_TEST_WAV");
        let track = load_track(std::path::Path::new(&wav)).unwrap();
        let piece = 10 * WHISPER_RATE;
        let abort = std::sync::Arc::default();
        let whisper_on = |context: &_, samples: &[f32]| {
            let region = Region {
                start: 0,
                onset: 0,
                end: samples.len(),
            };
            let lines =
                preview_pass(context, samples, 0, &[region], "Remote", "fr", "", &abort).unwrap();
            lines
                .iter()
                .map(|l| l.text.trim().to_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let model = crate::models::find().expect("a whisper model");
        let context = load_preview_whisper(&model, false).unwrap();
        let started = Instant::now();
        let text = whisper_on(&context, &track[..piece]);
        println!("whisper: {:?} {text}", started.elapsed());
        let started = Instant::now();
        let cohere = Cohere::load(
            &super::library().expect("CrispASR installed, or MINUTES_CRISPASR_LIB"),
            &crate::models::cohere().expect("the model downloaded, or MINUTES_COHERE_MODEL"),
        )
        .unwrap();
        println!("cohere loaded in {:?}", started.elapsed());
        let mut times = Vec::new();
        for samples in track.chunks(piece).filter(|c| c.len() == piece) {
            let started = Instant::now();
            let words = cohere.words(samples, "fr").unwrap();
            times.push(started.elapsed());
            let text: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
            println!("{:>6.0?} {}", times.last().unwrap(), text.join(" "));
        }
        times.sort();
        println!(
            "cohere, {} pieces of 10 s: median {:?}, 90th {:?}, max {:?}",
            times.len(),
            times[times.len() / 2],
            times[times.len() * 9 / 10],
            times[times.len() - 1]
        );
        println!("COHERE LOADED");
        std::thread::sleep(Duration::from_secs(4));
        drop(cohere);
        println!("COHERE FREED");
        std::thread::sleep(Duration::from_secs(4));
        println!("whisper again: {}", whisper_on(&context, &track[..piece]));
    }
}
