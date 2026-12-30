use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, unbounded};
use tinyasr::lid::Mode;
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, SAMPLE_RATE, Transcription, Word};

use crate::english_terms::CORE_ASR_HINTS;
use crate::state::LanguageSetting;

/// Minimum captured duration to bother running ASR (0.3 s at 16 kHz).
const MIN_SAMPLES: usize = (SAMPLE_RATE as usize * 3) / 10;
/// Audio accumulated before auto-LID picks the session language mid-stream (~2.8 s).
const AUTO_LID_TRIGGER_SAMPLES: usize = (SAMPLE_RATE as usize * 28) / 10;
/// tinylid hears one window of speech at a time; longer dictations are sampled at start, middle and end.
const LID_WINDOW_SAMPLES: usize = SAMPLE_RATE as usize * 15;
/// Russian is easily mistaken for its neighbours, so any language beyond Russian and English needs enough
/// speech, a high probability of its own
/// ("other" takes 0.1-0.3 even on clear speech) and next to nothing left for Russian.
const OTHER_MIN_SPEECH_SAMPLES: usize = SAMPLE_RATE as usize * 3;
const OTHER_MIN_PROB: f32 = 0.70;
const OTHER_OVER_RU: f32 = 20.0;
const SECOND_GUESS_MIN_PROB: f32 = 0.15;

#[derive(Debug, Clone)]
pub struct AsrResult {
    pub text: String,
    pub language: String,
    pub audio_ms: u64,
    pub lid_ms: u64,
    pub asr_ms: u64,
}

enum AsrCommand {
    Start {
        language: LanguageSetting,
        window_title: String,
    },
    Chunk(Vec<f32>),
    Finish {
        reply: Sender<Result<AsrResult, String>>,
    },
    Cancel,
    Shutdown,
}

pub struct AsrWorker {
    tx: Sender<AsrCommand>,
    handle: Option<JoinHandle<()>>,
}

impl AsrWorker {
    pub fn spawn(
        asr_path: &Path,
        vad_path: &Path,
        lid_path: &Path,
        threads: usize,
        custom_words: Vec<String>,
        on_ready: impl FnOnce(Result<(), String>) + Send + 'static,
    ) -> Self {
        let asr_path = asr_path.to_path_buf();
        let vad_path = vad_path.to_path_buf();
        let lid_path = lid_path.to_path_buf();
        let (tx, rx) = unbounded::<AsrCommand>();

        let handle = thread::Builder::new()
            .name("typeless-asr".into())
            .spawn(move || {
                let load_res = (|| -> Result<(Recognizers, Option<tinyasr::lid::Model>), String> {
                    let models = Recognizers::load(&asr_path, &vad_path, threads)?;

                    let lid = if lid_path.is_file() {
                        let lid_bytes = std::fs::read(&lid_path)
                            .map_err(|e| format!("Failed reading tinylid.bin: {e}"))?;
                        let vad_bytes = std::fs::read(&vad_path)
                            .map_err(|e| format!("Failed reading silero_vad.onnx: {e}"))?;
                        let mut m = tinyasr::lid::Model::from_bytes(&lid_bytes)
                            .map_err(|e| format!("Failed loading tinylid: {e}"))?;
                        let _ = m.set_vad(&vad_bytes);
                        m.set_threads(threads);
                        Some(m)
                    } else {
                        None
                    };
                    Ok((models, lid))
                })();

                match load_res {
                    Ok((models, lid)) => {
                        on_ready(Ok(()));
                        asr_loop(&models, lid.as_ref(), &custom_words, rx);
                    }
                    Err(e) => {
                        on_ready(Err(e));
                    }
                }
            })
            .expect("failed spawning typeless-asr thread");

        Self {
            tx,
            handle: Some(handle),
        }
    }

    pub fn start_session(&self, language: LanguageSetting, window_title: String) {
        let _ = self.tx.send(AsrCommand::Start {
            language,
            window_title,
        });
    }

    pub fn push_chunk(&self, samples: &[f32]) {
        if !samples.is_empty() {
            let _ = self.tx.send(AsrCommand::Chunk(samples.to_vec()));
        }
    }

    pub fn finish(&self) -> Receiver<Result<AsrResult, String>> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let _ = self.tx.send(AsrCommand::Finish { reply: reply_tx });
        reply_rx
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(AsrCommand::Cancel);
    }
}

impl Drop for AsrWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(AsrCommand::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct SessionState {
    language_pref: LanguageSetting,
    window_title: String,
    detected_lang: Option<String>,
    /// The mid-stream guess of the language has been made, whether it worked out or not.
    guessed: bool,
    /// Whole recording (Auto only): the language is decided again on all of it at the end.
    pcm: Vec<f32>,
    words: Vec<Word>,
    total_samples: usize,
    lid_ms: u64,
    asr_ms_accum: f64,
}

impl SessionState {
    fn new(language_pref: LanguageSetting, window_title: String) -> Self {
        Self {
            language_pref,
            window_title,
            detected_lang: language_pref.as_fixed_code().map(str::to_string),
            guessed: false,
            pcm: Vec::new(),
            words: Vec::new(),
            total_samples: 0,
            lid_ms: 0,
            asr_ms_accum: 0.0,
        }
    }
}

/// Languages Auto can choose, if their model is installed. Russian and English come first.
const AUTO_LANGS: [&str; 7] = ["ru", "en", "uk", "de", "fr", "es", "pl"];

/// How likely each of [`AUTO_LANGS`] is, averaged over the windows of a recording. The rest, up to 1, is "other".
#[derive(Debug, Clone, Copy, Default)]
struct LangOdds {
    p: [f32; AUTO_LANGS.len()],
    speech_samples: usize,
}

impl LangOdds {
    /// Russian unless the speech is mostly English, or long and unmistakably in another language.
    fn pick(self) -> &'static str {
        let [ru, en, others @ ..] = self.p;
        let (best, p) = self.best_other();
        if p >= OTHER_MIN_PROB
            && p >= ru * OTHER_OVER_RU
            && self.speech_samples >= OTHER_MIN_SPEECH_SAMPLES
        {
            best
        } else if en > ru + others.iter().sum::<f32>() {
            "en"
        } else {
            "ru"
        }
    }

    fn best_other(self) -> (&'static str, f32) {
        AUTO_LANGS.into_iter().zip(self.p).skip(2).fold(("uk", 0.0), |best, l| if l.1 > best.1 { l } else { best })
    }

    /// What to try when the picked language hears no words, as with a few short words of German.
    fn second_guess(self) -> Option<&'static str> {
        let (best, p) = self.best_other();
        (p >= SECOND_GUESS_MIN_PROB && p > self.p[0] && p > self.p[1]).then_some(best)
    }
}

/// Recognition models beyond the main English/Russian one, each loaded when its language is first spoken.
const EXTRA_MODELS: [(&str, &[&str]); 3] = [
    ("fr-de.tzf", &["fr", "de"]),
    ("en-es-it-pt.tzf", &["es"]),
    ("pl-cs-sk.tzf", &["pl"]),
];

struct ExtraModel {
    path: PathBuf,
    langs: &'static [&'static str],
    models: OnceCell<Models>,
}

struct Recognizers {
    main: Models,
    extra: Vec<ExtraModel>,
    vad_path: PathBuf,
    threads: usize,
}

impl Recognizers {
    fn load(asr_path: &Path, vad_path: &Path, threads: usize) -> Result<Self, String> {
        let dir = asr_path.parent().unwrap_or(Path::new("."));
        Ok(Self {
            main: load_models(asr_path, vad_path, threads)?,
            extra: EXTRA_MODELS
                .iter()
                .map(|&(file, langs)| ExtraModel {
                    path: dir.join(file),
                    langs,
                    models: OnceCell::new(),
                })
                .collect(),
            vad_path: vad_path.to_path_buf(),
            threads,
        })
    }

    fn installed(&self, lang: &str) -> bool {
        self.main.langs().contains(&lang)
            || self.extra.iter().any(|m| m.langs.contains(&lang) && m.path.is_file())
    }

    fn for_lang(&self, lang: &str) -> Result<&Models, String> {
        if self.main.langs().contains(&lang) {
            return Ok(&self.main);
        }
        let extra = self
            .extra
            .iter()
            .find(|m| m.langs.contains(&lang))
            .ok_or_else(|| format!("No speech model for {lang}"))?;
        if let Some(models) = extra.models.get() {
            return Ok(models);
        }
        if !extra.path.is_file() {
            return Err(format!(
                "{} speech model is missing. Run scripts/download-models.ps1",
                lang.to_uppercase()
            ));
        }
        let models = load_models(&extra.path, &self.vad_path, self.threads)?;
        Ok(extra.models.get_or_init(|| models))
    }
}

fn load_models(asr_path: &Path, vad_path: &Path, threads: usize) -> Result<Models, String> {
    let mut models = Models::load_file(asr_path, vad_path)
        .map_err(|e| format!("Failed loading TinyASR models: {e}"))?;
    models.set_threads(threads);
    Ok(models)
}

fn lid_windows(len: usize) -> Vec<std::ops::Range<usize>> {
    if len <= LID_WINDOW_SAMPLES {
        return vec![0..len];
    }
    let last = len - LID_WINDOW_SAMPLES;
    let starts = if last < LID_WINDOW_SAMPLES { vec![0, last] } else { vec![0, last / 2, last] };
    starts.into_iter().map(|s| s..s + LID_WINDOW_SAMPLES).collect()
}

fn language_odds(lid: &tinyasr::lid::Model, models: &Recognizers, pcm: &[f32]) -> LangOdds {
    let speech = lid.speech(pcm);
    let x = speech.as_deref().unwrap_or(pcm);
    let mut odds = LangOdds { speech_samples: x.len(), ..LangOdds::default() };
    if x.is_empty() {
        return odds;
    }
    let candidates: Vec<&str> = AUTO_LANGS.into_iter().filter(|l| models.installed(l)).collect();
    let windows = lid_windows(x.len());
    let share = 1.0 / windows.len() as f32;
    for w in windows {
        let probs = lid.predict_parallel(&x[w], Mode::Fast);
        let probs = lid.restrict(&probs, &candidates);
        for (code, p) in lid.languages().iter().zip(probs) {
            if let Some(i) = AUTO_LANGS.iter().position(|l| l == code) {
                odds.p[i] += p * share;
            }
        }
    }
    odds
}

fn detect_language(
    lid: Option<&tinyasr::lid::Model>,
    models: &Recognizers,
    pcm: &[f32],
) -> (LangOdds, u64) {
    let Some(lid) = lid else {
        return (LangOdds::default(), 0);
    };
    let t0 = Instant::now();
    let odds = language_odds(lid, models, pcm);
    (odds, t0.elapsed().as_millis() as u64)
}

fn create_transcription<'m>(
    models: &'m Recognizers,
    lang: &str,
    window_title: &str,
    custom_words: &[String],
) -> Result<Transcription<'m>, String> {
    let mut tx = Transcription::new(models.for_lang(lang)?, lang, DEFAULT_BEAM)?;
    let mut sources: Vec<(&str, f32)> = Vec::with_capacity(custom_words.len() + 2);
    let trimmed = window_title.trim();
    if !trimmed.is_empty() {
        sources.push((trimmed, 2.0));
    }
    // One source each: neighbours within a source are also expected to be said together.
    sources.extend(custom_words.iter().map(|w| (w.as_str(), 1.8)));
    if matches!(lang, "ru" | "uk") {
        sources.push((CORE_ASR_HINTS, 1.0));
    }
    if !sources.is_empty() {
        tx.set_context(&sources, DEFAULT_CONTEXT_SCORE);
    }
    Ok(tx)
}

fn drain_words(tx: &mut Transcription<'_>, words: &mut Vec<Word>, asr_ms_accum: &mut f64) {
    let t0 = Instant::now();
    while let Some(chunk) = tx.next() {
        words.extend(chunk);
    }
    *asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
}

fn asr_loop(
    models: &Recognizers,
    lid: Option<&tinyasr::lid::Model>,
    custom_words: &[String],
    rx: Receiver<AsrCommand>,
) {
    let mut state: Option<SessionState> = None;
    let mut active_tx: Option<Transcription<'_>> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            AsrCommand::Start {
                language,
                window_title,
            } => {
                active_tx = None;
                let s = SessionState::new(language, window_title);
                if let Some(fixed) = language.as_fixed_code() {
                    if let Ok(tx) = create_transcription(models, fixed, &s.window_title, custom_words)
                    {
                        active_tx = Some(tx);
                    }
                }
                state = Some(s);
            }
            AsrCommand::Chunk(samples) => {
                let Some(ref mut s) = state else {
                    continue;
                };
                s.total_samples += samples.len();
                if s.language_pref == LanguageSetting::Auto {
                    s.pcm.extend_from_slice(&samples);
                }

                if let Some(ref mut tx) = active_tx {
                    let t0 = Instant::now();
                    tx.push(&samples);
                    s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
                    drain_words(tx, &mut s.words, &mut s.asr_ms_accum);
                } else if !s.guessed && s.pcm.len() >= AUTO_LID_TRIGGER_SAMPLES {
                    // First guess, so text is ready the moment the key is released.
                    s.guessed = true;
                    let (odds, lid_ms) = detect_language(lid, models, &s.pcm);
                    let lang = odds.pick();
                    s.lid_ms = lid_ms;
                    if let Ok(mut tx) =
                        create_transcription(models, lang, &s.window_title, custom_words)
                    {
                        s.detected_lang = Some(lang.to_string());
                        let t0 = Instant::now();
                        tx.push(&s.pcm);
                        s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
                        drain_words(&mut tx, &mut s.words, &mut s.asr_ms_accum);
                        active_tx = Some(tx);
                    }
                }
            }
            AsrCommand::Finish { reply } => {
                let Some(mut s) = state.take() else {
                    let _ = reply.send(Err("No active ASR session".into()));
                    continue;
                };
                let mut tx_opt = active_tx.take();
                let audio_ms = ((s.total_samples as f64 / SAMPLE_RATE as f64) * 1000.0) as u64;

                if s.total_samples < MIN_SAMPLES {
                    let _ = reply.send(Ok(AsrResult {
                        text: String::new(),
                        language: s.detected_lang.unwrap_or_else(|| "ru".to_string()),
                        audio_ms,
                        lid_ms: 0,
                        asr_ms: 0,
                    }));
                    continue;
                }

                let result = (|| -> Result<AsrResult, String> {
                    let mut second_guess = None;
                    if s.language_pref == LanguageSetting::Auto {
                        // Decide on the whole phrase; if the first guess was wrong, start over.
                        let (odds, lid_ms) = detect_language(lid, models, &s.pcm);
                        let lang = odds.pick();
                        second_guess = odds.second_guess().filter(|&l| l != lang);
                        s.lid_ms += lid_ms;
                        if tx_opt.is_none() || s.detected_lang.as_deref() != Some(lang) {
                            let mut tx =
                                create_transcription(models, lang, &s.window_title, custom_words)?;
                            s.words.clear();
                            let t0 = Instant::now();
                            tx.push(&s.pcm);
                            s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
                            s.detected_lang = Some(lang.to_string());
                            tx_opt = Some(tx);
                        }
                    }

                    let mut tx = match (tx_opt, s.detected_lang.as_deref()) {
                        (Some(tx), _) => tx,
                        // Says why the session could not start, e.g. a missing model.
                        (None, lang) => create_transcription(
                            models,
                            lang.unwrap_or("ru"),
                            &s.window_title,
                            custom_words,
                        )
                        .and(Err("Failed starting speech recognition".to_string()))?,
                    };
                    let t0 = Instant::now();
                    tx.finish();
                    while let Some(chunk) = tx.next() {
                        s.words.extend(chunk);
                    }
                    if let (true, Some(lang)) = (s.words.is_empty(), second_guess) {
                        let mut tx =
                            create_transcription(models, lang, &s.window_title, custom_words)?;
                        tx.push(&s.pcm);
                        tx.finish();
                        while let Some(chunk) = tx.next() {
                            s.words.extend(chunk);
                        }
                        if !s.words.is_empty() {
                            s.detected_lang = Some(lang.to_string());
                        }
                    }
                    s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;

                    Ok(AsrResult {
                        text: format_words(&s.words).trim().to_string(),
                        language: s.detected_lang.unwrap_or_else(|| "ru".to_string()),
                        audio_ms,
                        lid_ms: s.lid_ms,
                        asr_ms: s.asr_ms_accum.round() as u64,
                    })
                })();

                let _ = reply.send(result);
            }
            AsrCommand::Cancel => {
                active_tx = None;
                state = None;
            }
            AsrCommand::Shutdown => {
                break;
            }
        }
    }
}

pub fn format_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn odds(ru: f32, en: f32, uk: f32, secs: usize) -> &'static str {
        LangOdds { p: [ru, en, uk, 0.0, 0.0, 0.0, 0.0], speech_samples: secs * SAMPLE_RATE as usize }.pick()
    }

    #[test]
    fn russian_wins_unless_ukrainian_is_unmistakable() {
        assert_eq!(odds(0.90, 0.0, 0.05, 6), "ru");
        assert_eq!(odds(0.10, 0.0, 0.80, 6), "ru");
        assert_eq!(odds(0.0, 0.0, 0.55, 6), "ru");
        assert_eq!(odds(0.01, 0.0, 0.99, 1), "ru"); // too short to trust
        assert_eq!(odds(0.01, 0.0, 0.80, 6), "uk");
    }

    #[test]
    fn english_needs_more_than_russian_and_ukrainian_together() {
        assert_eq!(odds(0.60, 0.30, 0.10, 6), "ru");
        assert_eq!(odds(0.20, 0.40, 0.35, 6), "ru");
        assert_eq!(odds(0.10, 0.33, 0.02, 2), "en"); // unsure, but nothing speaks for Russian
    }

    #[test]
    fn unsure_german_is_the_second_guess_but_russian_never_loses_its_place() {
        let odds = |ru, en, de| LangOdds { p: [ru, en, 0.0, de, 0.0, 0.0, 0.0], speech_samples: 32_000 };
        assert_eq!(odds(0.01, 0.07, 0.20).pick(), "ru");
        assert_eq!(odds(0.01, 0.07, 0.20).second_guess(), Some("de"));
        assert_eq!(odds(0.40, 0.0, 0.20).second_guess(), None);
        assert_eq!(odds(0.0, 0.0, 0.05).second_guess(), None);
    }

    #[test]
    fn lid_windows_cover_start_middle_and_end() {
        let sec = SAMPLE_RATE as usize;
        assert_eq!(lid_windows(5 * sec), vec![0..5 * sec]);
        assert_eq!(lid_windows(20 * sec), vec![0..15 * sec, 5 * sec..20 * sec]);
        let long = lid_windows(60 * sec);
        assert_eq!((long.len(), long[2].end), (3, 60 * sec));
    }

    #[test]
    fn format_words_respects_join_flag() {
        let words = vec![
            Word {
                text: "Hello".into(),
                start: 0.0,
                end: 0.3,
                join: false,
            },
            Word {
                text: ",".into(),
                start: 0.3,
                end: 0.35,
                join: true,
            },
            Word {
                text: "world".into(),
                start: 0.4,
                end: 0.8,
                join: false,
            },
            Word {
                text: "!".into(),
                start: 0.8,
                end: 0.85,
                join: true,
            },
        ];
        assert_eq!(format_words(&words), "Hello, world!");
    }
}
