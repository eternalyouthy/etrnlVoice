use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, unbounded};
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, SAMPLE_RATE, Transcription, Word};

use crate::english_terms::CORE_ASR_HINTS;
use crate::state::LanguageSetting;

/// Minimum captured duration to bother running ASR (0.3 s at 16 kHz).
const MIN_SAMPLES: usize = (SAMPLE_RATE as usize * 3) / 10;
/// Audio accumulated before auto-LID picks the session language mid-stream (~2.8 s).
const AUTO_LID_TRIGGER_SAMPLES: usize = (SAMPLE_RATE as usize * 28) / 10;
/// Cap audio fed to tinylid so detection stays fast (~40-80 ms) on long dictations.
const MAX_LID_SAMPLES: usize = SAMPLE_RATE as usize * 8;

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
            .name("etrnl-asr".into())
            .spawn(move || {
                let load_res = (|| -> Result<(Models, Option<tinyasr::lid::Model>), String> {
                    let mut models = Models::load_file(&asr_path, &vad_path)
                        .map_err(|e| format!("Failed loading TinyASR models: {e}"))?;
                    models.set_threads(threads);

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
            .expect("failed spawning etrnl-asr thread");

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
    pending_pcm: Vec<f32>,
    words: Vec<Word>,
    total_samples: usize,
    lid_ms: u64,
    asr_ms_accum: f64,
    started_streaming: bool,
}

impl SessionState {
    fn new(language_pref: LanguageSetting, window_title: String) -> Self {
        Self {
            language_pref,
            window_title,
            detected_lang: language_pref.as_fixed_code().map(str::to_string),
            pending_pcm: Vec::with_capacity(AUTO_LID_TRIGGER_SAMPLES + SAMPLE_RATE as usize),
            words: Vec::new(),
            total_samples: 0,
            lid_ms: 0,
            asr_ms_accum: 0.0,
            started_streaming: false,
        }
    }
}

fn detect_language(
    models: &Models,
    lid: Option<&tinyasr::lid::Model>,
    pcm: &[f32],
) -> (String, u64) {
    let Some(lid_model) = lid else {
        return ("ru".to_string(), 0);
    };
    let slice = if pcm.len() > MAX_LID_SAMPLES {
        &pcm[..MAX_LID_SAMPLES]
    } else {
        pcm
    };
    let allowed = models.langs();
    let t0 = Instant::now();
    let lang = lid_model
        .detect(slice, &allowed)
        .map(|(code, _p)| code)
        .unwrap_or_else(|| "ru".to_string());
    let ms = t0.elapsed().as_millis() as u64;
    (lang, ms)
}

fn create_transcription<'m>(
    models: &'m Models,
    lang: &str,
    window_title: &str,
    custom_words: &[String],
) -> Result<Transcription<'m>, String> {
    let mut tx = Transcription::new(models, lang, DEFAULT_BEAM)?;
    let mut sources: Vec<(&str, f32)> = Vec::with_capacity(3);
    let trimmed = window_title.trim();
    if !trimmed.is_empty() {
        sources.push((trimmed, 2.0));
    }
    let custom_joined = custom_words.join(" ");
    if !custom_joined.is_empty() {
        sources.push((custom_joined.as_str(), 1.8));
    }
    if !lang.eq_ignore_ascii_case("en") {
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
    models: &Models,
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
                let mut s = SessionState::new(language, window_title);
                if let Some(fixed) = language.as_fixed_code() {
                    if let Ok(tx) = create_transcription(models, fixed, &s.window_title, custom_words)
                    {
                        s.started_streaming = true;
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

                if let Some(ref mut tx) = active_tx {
                    let t0 = Instant::now();
                    tx.push(&samples);
                    s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
                    drain_words(tx, &mut s.words, &mut s.asr_ms_accum);
                    continue;
                }

                s.pending_pcm.extend_from_slice(&samples);
                if s.language_pref == LanguageSetting::Auto
                    && s.pending_pcm.len() >= AUTO_LID_TRIGGER_SAMPLES
                {
                    let (lang, lid_ms) = detect_language(models, lid, &s.pending_pcm);
                    s.lid_ms = lid_ms;
                    s.detected_lang = Some(lang.clone());
                    if let Ok(mut tx) =
                        create_transcription(models, &lang, &s.window_title, custom_words)
                    {
                        let t0 = Instant::now();
                        tx.push(&s.pending_pcm);
                        s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
                        s.pending_pcm.clear();
                        s.started_streaming = true;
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
                    if tx_opt.is_none() {
                        let lang = if let Some(existing) = s.detected_lang.clone() {
                            existing
                        } else {
                            let (det, lid_ms) = detect_language(models, lid, &s.pending_pcm);
                            s.lid_ms = lid_ms;
                            det
                        };
                        s.detected_lang = Some(lang.clone());
                        let mut tx =
                            create_transcription(models, &lang, &s.window_title, custom_words)?;
                        let t0 = Instant::now();
                        tx.push(&s.pending_pcm);
                        s.asr_ms_accum += t0.elapsed().as_secs_f64() * 1000.0;
                        s.pending_pcm.clear();
                        tx_opt = Some(tx);
                    }

                    let mut tx = tx_opt.unwrap();
                    let t0 = Instant::now();
                    tx.finish();
                    while let Some(chunk) = tx.next() {
                        s.words.extend(chunk);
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
