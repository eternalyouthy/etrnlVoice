use std::env;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, StreamConfig};
use hound::{SampleFormat as WavSampleFormat, WavReader, WavSpec, WavWriter};
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, SAMPLE_RATE, Transcription, Word};

struct Config {
    list_mics: bool,
    wav_path: Option<PathBuf>,
    record: bool,
    save_wav: Option<PathBuf>,
    mic_filter: Option<String>,
    models_dir: PathBuf,
    lang: String,
    threads: usize,
    bench_threads: bool,
    context: Vec<String>,
    beam: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            list_mics: false,
            wav_path: None,
            record: false,
            save_wav: None,
            mic_filter: None,
            models_dir: PathBuf::from("./models"),
            lang: "auto".to_string(),
            threads: 4,
            bench_threads: false,
            context: Vec::new(),
            beam: DEFAULT_BEAM,
        }
    }
}

fn print_usage() {
    eprintln!(
        "\
Usage: asr-cli [OPTIONS]

Options:
  --list-mics            List available input microphones and exit
  --wav <path>           Transcribe a WAV file (int 16/24/32 or float 32)
  --record               Record from microphone until Enter is pressed
  --save-wav <path>      Optional path to save recorded 16 kHz mono WAV
  --mic <substring>      Select input device matching substring
  --models-dir <dir>     Directory with en-ru-uk.tzf, silero_vad.onnx, tinylid.bin (default: ./models)
  --lang <code|auto>     Language: auto, ru, en, or uk (default: auto)
  --threads <N>          CPU threads for TinyASR (default: 4)
  --bench-threads        Benchmark 1, 2, 4, and 8 threads on the same audio
  --context <csv>        Comma-separated hotword phrases for biasing
  --beam <N>             Beam width (default: {DEFAULT_BEAM})
  -h, --help             Show this help message"
    );
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config::default();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return Err("No mode specified. Use --list-mics, --wav <path>, or --record.".into());
    }

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next = |idx: &mut usize, flag: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("Missing value for {flag}"))
        };

        match arg {
            "--list-mics" => cfg.list_mics = true,
            "--wav" => cfg.wav_path = Some(PathBuf::from(next(&mut i, "--wav")?)),
            "--record" => cfg.record = true,
            "--save-wav" => cfg.save_wav = Some(PathBuf::from(next(&mut i, "--save-wav")?)),
            "--mic" => cfg.mic_filter = Some(next(&mut i, "--mic")?),
            "--models-dir" => cfg.models_dir = PathBuf::from(next(&mut i, "--models-dir")?),
            "--lang" => cfg.lang = next(&mut i, "--lang")?.to_lowercase(),
            "--threads" => {
                let v = next(&mut i, "--threads")?;
                cfg.threads = v
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("Invalid thread count: {v}"))?;
            }
            "--bench-threads" => cfg.bench_threads = true,
            "--context" => {
                let raw = next(&mut i, "--context")?;
                cfg.context = raw
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "--beam" => {
                let v = next(&mut i, "--beam")?;
                cfg.beam = v
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("Invalid beam width: {v}"))?;
            }
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
        i += 1;
    }

    if !cfg.list_mics && cfg.wav_path.is_none() && !cfg.record {
        return Err("Specify one of: --list-mics, --wav <path>, or --record.".into());
    }
    if cfg.wav_path.is_some() && cfg.record {
        return Err("Use either --wav or --record, not both.".into());
    }
    Ok(cfg)
}

fn device_label(device: &cpal::Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "<unknown device>".to_string())
}

fn list_microphones() -> Result<(), String> {
    let host = cpal::default_host();
    let default_name = host.default_input_device().map(|d| device_label(&d));
    let devices = host
        .input_devices()
        .map_err(|e| format!("Failed to enumerate input devices: {e}"))?;

    let mut count = 0usize;
    for dev in devices {
        let name = device_label(&dev);
        let is_default = default_name.as_deref() == Some(name.as_str());
        if is_default {
            println!("[default] {name}");
        } else {
            println!("          {name}");
        }
        count += 1;
    }
    if count == 0 {
        println!("No input devices found.");
    }
    Ok(())
}

fn resample_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.is_empty() || src_rate == dst_rate {
        return input.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = input[idx.min(input.len() - 1)];
        let b = input[(idx + 1).min(input.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

fn load_wav_16k_mono(path: &Path) -> Result<Vec<f32>, String> {
    let mut reader =
        WavReader::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    if channels == 0 {
        return Err("WAV file reports 0 channels".into());
    }

    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (WavSampleFormat::Float, 32) => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed reading float32 samples: {e}"))?,
        (WavSampleFormat::Int, 8) => reader
            .samples::<i8>()
            .map(|r| r.map(|s| s as f32 / i8::MAX as f32))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed reading int8 samples: {e}"))?,
        (WavSampleFormat::Int, 16) => reader
            .samples::<i16>()
            .map(|r| r.map(|s| s as f32 / 32768.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed reading int16 samples: {e}"))?,
        (WavSampleFormat::Int, 24) => reader
            .samples::<i32>()
            .map(|r| r.map(|s| s as f32 / 8_388_608.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed reading int24 samples: {e}"))?,
        (WavSampleFormat::Int, 32) => reader
            .samples::<i32>()
            .map(|r| r.map(|s| s as f32 / 2_147_483_648.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed reading int32 samples: {e}"))?,
        (fmt, bits) => {
            return Err(format!("Unsupported WAV format: {fmt:?}, {bits} bits"));
        }
    };

    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    let inv_ch = 1.0 / channels as f32;
    for chunk in interleaved.chunks_exact(channels) {
        let sum: f32 = chunk.iter().copied().sum();
        mono.push((sum * inv_ch).clamp(-1.0, 1.0));
    }

    Ok(resample_linear(&mono, spec.sample_rate, SAMPLE_RATE))
}

fn save_wav_16k_mono(path: &Path, pcm: &[f32]) -> Result<(), String> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: WavSampleFormat::Int,
    };
    let mut writer =
        WavWriter::create(path, spec).map_err(|e| format!("Failed creating {}: {e}", path.display()))?;
    for &sample in pcm {
        let v = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        writer
            .write_sample(v)
            .map_err(|e| format!("Failed writing WAV sample: {e}"))?;
    }
    writer
        .finalize()
        .map_err(|e| format!("Failed finalizing WAV: {e}"))
}

fn record_from_mic(mic_filter: Option<&str>) -> Result<Vec<f32>, String> {
    let host = cpal::default_host();
    let device = if let Some(filter) = mic_filter {
        let needle = filter.to_lowercase();
        let mut found = None;
        for dev in host
            .input_devices()
            .map_err(|e| format!("Failed to list microphones: {e}"))?
        {
            if device_label(&dev).to_lowercase().contains(&needle) {
                found = Some(dev);
                break;
            }
        }
        found.ok_or_else(|| format!("No microphone matching '{filter}' found"))?
    } else {
        host.default_input_device()
            .ok_or_else(|| "No default input microphone found".to_string())?
    };

    let dev_name = device_label(&device);
    let supported = device
        .default_input_config()
        .map_err(|e| format!("Failed getting default input config: {e}"))?;
    let sample_rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();

    let buf: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::with_capacity(
        sample_rate as usize * 15,
    )));
    let buf_cb = Arc::clone(&buf);

    let push_interleaved = move |data: &[f32]| {
        if let Ok(mut guard) = buf_cb.lock() {
            let inv = 1.0 / channels as f32;
            for frame in data.chunks_exact(channels) {
                let sum: f32 = frame.iter().copied().sum();
                guard.push((sum * inv).clamp(-1.0, 1.0));
            }
        }
    };

    let err_fn = |err| eprintln!("[audio error] {err}");

    let stream = match sample_format {
        SampleFormat::F32 => device
            .build_input_stream(config, move |data: &[f32], _| push_interleaved(data), err_fn, None)
            .map_err(|e| format!("Failed to build f32 input stream: {e}"))?,
        SampleFormat::I16 => {
            let buf_i16 = Arc::clone(&buf);
            device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        if let Ok(mut guard) = buf_i16.lock() {
                            let inv = 1.0 / channels as f32;
                            for frame in data.chunks_exact(channels) {
                                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                                guard.push((sum * inv).clamp(-1.0, 1.0));
                            }
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to build i16 input stream: {e}"))?
        }
        SampleFormat::U16 => {
            let buf_u16 = Arc::clone(&buf);
            device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        if let Ok(mut guard) = buf_u16.lock() {
                            let inv = 1.0 / channels as f32;
                            for frame in data.chunks_exact(channels) {
                                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                                guard.push((sum * inv).clamp(-1.0, 1.0));
                            }
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to build u16 input stream: {e}"))?
        }
        other => return Err(format!("Unsupported microphone sample format: {other:?}")),
    };

    stream
        .play()
        .map_err(|e| format!("Failed to start recording: {e}"))?;

    println!("Recording from '{dev_name}' ({sample_rate} Hz, {channels} ch)...");
    print!("Press Enter to stop: ");
    io::stdout().flush().ok();

    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("Failed reading stdin: {e}"))?;
    drop(stream);

    let mono = buf
        .lock()
        .map_err(|_| "Audio buffer mutex poisoned".to_string())?
        .clone();

    Ok(resample_linear(&mono, sample_rate, SAMPLE_RATE))
}

fn format_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

fn detect_language(
    models_dir: &Path,
    vad_path: &Path,
    pcm: &[f32],
    allowed: &[&str],
) -> Result<(String, f32, f64), String> {
    let lid_path = models_dir.join("tinylid.bin");
    let lid_bytes =
        std::fs::read(&lid_path).map_err(|e| format!("Failed reading {}: {e}", lid_path.display()))?;
    let vad_bytes =
        std::fs::read(vad_path).map_err(|e| format!("Failed reading {}: {e}", vad_path.display()))?;

    let mut lid = tinyasr::lid::Model::from_bytes(&lid_bytes)
        .map_err(|e| format!("Failed loading tinylid: {e}"))?;
    lid.set_vad(&vad_bytes)
        .map_err(|e| format!("Failed binding VAD to tinylid: {e}"))?;

    let t0 = Instant::now();
    let result = lid.detect(pcm, allowed);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    match result {
        Some((lang, prob)) => Ok((lang, prob, ms)),
        None => Err("tinylid could not detect language (no speech detected)".into()),
    }
}

fn transcribe_once(
    models: &Models,
    lang: &str,
    pcm: &[f32],
    beam: usize,
    context: &[String],
) -> Result<(String, f64), String> {
    let t0 = Instant::now();
    let mut tx = Transcription::new(models, lang, beam)?;
    if !context.is_empty() {
        let refs: Vec<&str> = context.iter().map(String::as_str).collect();
        tx.set_context_phrases(&refs, DEFAULT_CONTEXT_SCORE);
    }
    tx.push(pcm);
    tx.finish();

    let mut all_words = Vec::new();
    while let Some(chunk) = tx.next() {
        all_words.extend(chunk);
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok((format_words(&all_words), ms))
}

fn run() -> Result<(), String> {
    let cfg = parse_args()?;
    if cfg.list_mics {
        return list_microphones();
    }

    let pcm = if let Some(ref wav_path) = cfg.wav_path {
        load_wav_16k_mono(wav_path)?
    } else {
        record_from_mic(cfg.mic_filter.as_deref())?
    };

    if let Some(ref save_path) = cfg.save_wav {
        save_wav_16k_mono(save_path, &pcm)?;
        println!("Saved recorded audio to {}", save_path.display());
    }

    let audio_s = pcm.len() as f64 / SAMPLE_RATE as f64;
    let audio_ms = audio_s * 1000.0;
    println!("Audio: {audio_s:.2} s ({} samples @ 16 kHz mono)", pcm.len());
    if pcm.is_empty() {
        return Err("Audio buffer is empty.".into());
    }

    let asr_path = cfg.models_dir.join("en-ru-uk.tzf");
    let vad_path = cfg.models_dir.join("silero_vad.onnx");

    let t_load = Instant::now();
    let mut models = Models::load_file(&asr_path, &vad_path)
        .map_err(|e| format!("Failed loading TinyASR models: {e}"))?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    println!(
        "Loaded TinyASR models in {load_ms:.1} ms (langs: {:?})",
        models.langs()
    );

    let (lang, lid_info) = if cfg.lang == "auto" {
        let allowed = models.langs();
        let (detected, prob, lid_ms) = detect_language(&cfg.models_dir, &vad_path, &pcm, &allowed)?;
        println!("Language (auto): {detected} (p={prob:.3}, lid={lid_ms:.1} ms)");
        (detected, Some(lid_ms))
    } else {
        println!("Language (fixed): {}", cfg.lang);
        (cfg.lang.clone(), None)
    };

    if cfg.bench_threads {
        let thread_counts = [1usize, 2, 4, 8];
        println!();
        println!("| threads | lid_ms | asr_ms | RTF    |");
        println!("|---------|--------|--------|--------|");
        let mut last_text = String::new();
        for &threads in &thread_counts {
            models.set_threads(threads);
            let (text, asr_ms) = transcribe_once(&models, &lang, &pcm, cfg.beam, &cfg.context)?;
            let rtf = if audio_ms > 0.0 { asr_ms / audio_ms } else { 0.0 };
            let lid_col = lid_info
                .map(|v| format!("{v:6.1}"))
                .unwrap_or_else(|| "   n/a".to_string());
            println!("| {threads:7} | {lid_col} | {asr_ms:6.1} | {rtf:6.4} |");
            last_text = text;
        }
        println!("\nTranscript:\n{last_text}");
    } else {
        models.set_threads(cfg.threads);
        let (text, asr_ms) = transcribe_once(&models, &lang, &pcm, cfg.beam, &cfg.context)?;
        let rtf = if audio_ms > 0.0 { asr_ms / audio_ms } else { 0.0 };
        println!("Threads: {} | asr={asr_ms:.1} ms | RTF={rtf:.4}", cfg.threads);
        println!("\nTranscript:\n{text}");
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
