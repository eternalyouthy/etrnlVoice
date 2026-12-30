use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use ringbuf::traits::{Consumer, Producer, Split};

pub const LEVEL_BANDS: usize = 9;
/// Low, middle and high part of the voice.
pub const TONE_PARTS: usize = 3;
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Shared lock-free 9-band visualizer levels (0.0..=1.0 stored as f32 bits).
#[derive(Clone)]
pub struct SharedLevels {
    bands: Arc<[AtomicU32; LEVEL_BANDS]>,
    rms: Arc<AtomicU32>,
    tone: Arc<[AtomicU32; TONE_PARTS]>,
}

impl Default for SharedLevels {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedLevels {
    pub fn new() -> Self {
        Self {
            bands: Arc::new(std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits()))),
            rms: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
            tone: Arc::new(std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits()))),
        }
    }

    pub fn set(&self, values: &[f32; LEVEL_BANDS], rms: f32) {
        for (slot, &val) in self.bands.iter().zip(values.iter()) {
            slot.store(val.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
        self.rms.store(rms.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn clear(&self) {
        self.set(&[0.0; LEVEL_BANDS], 0.0);
    }

    pub fn snapshot(&self) -> [f32; LEVEL_BANDS] {
        std::array::from_fn(|i| f32::from_bits(self.bands[i].load(Ordering::Relaxed)))
    }

    pub fn set_tone(&self, tone: &[f32; TONE_PARTS]) {
        for (slot, v) in self.tone.iter().zip(tone) {
            slot.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// Shares of the low, middle and high part in the sound; see `BandAnalyzer::tone`.
    pub fn tone(&self) -> [f32; TONE_PARTS] {
        std::array::from_fn(|i| f32::from_bits(self.tone[i].load(Ordering::Relaxed)))
    }

    pub fn rms(&self) -> f32 {
        f32::from_bits(self.rms.load(Ordering::Relaxed))
    }
}

pub fn list_input_devices() -> (Vec<String>, Option<String>) {
    let host = cpal::default_host();
    let default_name = host.default_input_device().and_then(|d| device_name(&d));
    let mut names = Vec::new();
    if let Ok(devs) = host.input_devices() {
        for d in devs {
            if let Some(name) = device_name(&d) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    (names, default_name)
}

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

fn pick_device(preferred: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(name) = preferred {
        if let Ok(devs) = host.input_devices() {
            for d in devs {
                if device_name(&d).as_deref() == Some(name) {
                    return Some(d);
                }
            }
        }
    }
    host.default_input_device()
}

/// Resamples sound that arrives in pieces of any length, without a seam between them.
struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Input that the next output samples still need.
    rest: Vec<f32>,
    /// Where in `rest` the next output sample lies.
    pos: f64,
}

impl Resampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self { step: src_rate as f64 / dst_rate as f64, rest: Vec::new(), pos: 0.0 }
    }

    fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        out.clear();
        if self.step == 1.0 {
            out.extend_from_slice(input);
            return;
        }
        self.rest.extend_from_slice(input);
        let used = if self.step == 3.0 {
            // Exact 3:1 average for the most common 48 kHz -> 16 kHz microphone path.
            out.extend(self.rest.chunks_exact(3).map(|c| (c[0] + c[1] + c[2]) * (1.0 / 3.0)));
            out.len() * 3
        } else {
            while (self.pos as usize) + 1 < self.rest.len() {
                let i = self.pos as usize;
                let (a, b) = (self.rest[i], self.rest[i + 1]);
                out.push(a + (b - a) * self.pos.fract() as f32);
                self.pos += self.step;
            }
            let used = (self.pos as usize).min(self.rest.len());
            self.pos -= used as f64;
            used
        };
        self.rest.drain(..used);
    }
}

/// Lightweight 9-band Goertzel analyzer driving the voice visuals.
/// Levels are relative to the speaker's own recent loudness, so a quiet microphone
/// moves the strings, glow and bars as much as a loud one, while room noise stays flat.
pub struct BandAnalyzer {
    sample_rate: f32,
    coeffs: [f32; LEVEL_BANDS],
    smoothed: [f32; LEVEL_BANDS],
    noise_rms: f32,
    /// How loud this speaker's stressed syllables usually are.
    usual_rms: f32,
    peak_mag: f32,
    lowpass: [f32; TONE_PARTS - 1],
    /// Second stage of the high part, so vowels do not leak into it.
    high_lowpass: f32,
    /// Shares of the low, middle and high part in the latest sound; they add up to 1.
    /// "u" is mostly low, "a" middle, "s" high.
    pub tone: [f32; TONE_PARTS],
}

impl Default for BandAnalyzer {
    fn default() -> Self {
        Self::new(TARGET_SAMPLE_RATE)
    }
}

impl BandAnalyzer {
    const FREQS: [f32; LEVEL_BANDS] = [
        110.0, 180.0, 290.0, 440.0, 680.0, 1050.0, 1600.0, 2400.0, 3500.0,
    ];
    /// Speech energy falls with frequency; this evens the bands out.
    const TILT: [f32; LEVEL_BANDS] = [1.0, 1.0, 1.1, 1.3, 1.8, 2.6, 3.6, 5.0, 7.0];
    const NOISE_MIN: f32 = 0.0004;
    const NOISE_MAX: f32 = 0.006;
    const PEAK_MIN: f32 = 0.006;
    /// Where the low part ends and the high one begins, Hz.
    const SPLITS: [f32; TONE_PARTS - 1] = [400.0, 1800.0];
    const TONE_TILT: [f32; TONE_PARTS] = [1.0, 1.5, 3.5];

    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        Self {
            sample_rate: sr,
            coeffs: std::array::from_fn(|i| 2.0 * (TAU * Self::FREQS[i] / sr).cos()),
            smoothed: [0.0; LEVEL_BANDS],
            noise_rms: 0.0015,
            usual_rms: Self::PEAK_MIN,
            peak_mag: Self::PEAK_MIN,
            lowpass: [0.0; TONE_PARTS - 1],
            high_lowpass: 0.0,
            tone: [1.0, 0.0, 0.0],
        }
    }

    pub fn update(&mut self, samples_16k: &[f32]) -> ([f32; LEVEL_BANDS], f32) {
        if samples_16k.is_empty() {
            for s in &mut self.smoothed {
                *s *= 0.8;
            }
            return (self.smoothed, 0.0);
        }

        let dt = samples_16k.len() as f32 / self.sample_rate;
        let n = samples_16k.len().min(512);
        let slice = &samples_16k[samples_16k.len() - n..];
        let inv_n = 1.0 / n as f32;
        let rms = (slice.iter().map(|x| x * x).sum::<f32>() * inv_n).sqrt();

        // Noise floor drops at once and creeps up slowly; peaks jump up and fade over seconds.
        self.noise_rms = if rms < self.noise_rms {
            rms
        } else {
            self.noise_rms * (1.0 + 0.15 * dt)
        }
        .clamp(Self::NOISE_MIN, Self::NOISE_MAX);
        let fade = (-dt / 4.0).exp();
        self.split_tone(samples_16k);

        let mut mags = [0.0_f32; LEVEL_BANDS];
        for (band, mag) in mags.iter_mut().enumerate() {
            let c = self.coeffs[band];
            let (mut s1, mut s2) = (0.0_f32, 0.0_f32);
            for &x in slice {
                let s0 = x + c * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0);
            *mag = power.sqrt() * inv_n * 2.0 * Self::TILT[band];
        }
        let loudest = mags.iter().copied().fold(0.0_f32, f32::max);
        self.peak_mag = (self.peak_mag * fade).max(loudest).max(Self::PEAK_MIN);

        // Closed at the noise floor, fully open a few times above it.
        let g = ((rms / self.noise_rms - 2.0) / 3.0).clamp(0.0, 1.0);
        let gate = g * g * (3.0 - 2.0 * g);
        // Follows the speaker over a few syllables: emphasis has room above it, and a key click or
        // a knock is over before it can make the speech after it look quiet. Pauses hardly count.
        let tau = match (rms > self.usual_rms, gate > 0.5) {
            (true, _) => 0.6,
            (false, true) => 1.5,
            (false, false) => 8.0,
        };
        self.usual_rms += (rms - self.usual_rms) * (1.0 - (-dt / tau).exp());
        self.usual_rms = self.usual_rms.max(Self::PEAK_MIN);
        // Nearly linear up to usual speech, then bends towards 1 without ever sticking to it.
        let loudness = (0.75 * (rms / self.usual_rms).powf(0.8)).tanh() * gate;

        for (band, mag) in mags.iter().enumerate() {
            let shape = (mag / self.peak_mag).powf(0.5) * gate;
            let raw = (0.55 * loudness + 0.65 * shape).min(0.92);
            let tau = if raw > self.smoothed[band] { 0.012 } else { 0.045 };
            self.smoothed[band] += (raw - self.smoothed[band]) * (1.0 - (-dt / tau).exp());
        }

        (self.smoothed, loudness)
    }

    fn split_tone(&mut self, samples: &[f32]) {
        let k = Self::SPLITS.map(|f| 1.0 - (-TAU * f / self.sample_rate).exp());
        let mut power = [0.0_f32; TONE_PARTS];
        for &x in samples {
            for (low, k) in self.lowpass.iter_mut().zip(k) {
                *low += (x - *low) * k;
            }
            let [low, mid] = self.lowpass;
            self.high_lowpass += (x - mid - self.high_lowpass) * k[1];
            let high = x - mid - self.high_lowpass;
            for (sum, part) in power.iter_mut().zip([low, mid - low, high]) {
                *sum += part * part;
            }
        }
        for (p, tilt) in power.iter_mut().zip(Self::TONE_TILT) {
            *p *= tilt * tilt;
        }
        let total: f32 = power.iter().sum();
        if total > 0.0 {
            self.tone = power.map(|p| p / total);
        }
    }
}

/// Whether a stream error means no more sound will come. The rest are notices about a stream that
/// goes on: a glitch in the buffer, or Windows moving it to a new default microphone.
fn ends_stream(kind: ErrorKind) -> bool {
    !matches!(kind, ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied)
}

/// Mixes what the microphone delivers down to mono and hands it to `samples`.
fn build_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut samples: HeapProd<f32>,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let on_data = move |data: &[T], _: &cpal::InputCallbackInfo| {
        for frame in data.chunks_exact(channels) {
            let mono = frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
            // A single NaN from a driver would stay in the filters for good.
            let mono = if mono.is_finite() { mono.clamp(-1.0, 1.0) } else { 0.0 };
            let _ = samples.try_push(mono);
        }
    };
    device
        .build_input_stream(config, on_data, on_error, None)
        .map_err(|e| format!("Failed opening mic stream: {e}"))
}

/// An open microphone.
struct MicStream {
    _stream: cpal::Stream,
    samples: HeapCons<f32>,
    sample_rate: u32,
    resampler: Resampler,
    /// Set once the stream has died and has to be opened again.
    lost: Arc<AtomicBool>,
}

impl MicStream {
    fn open(preferred_mic: Option<&str>) -> Result<Self, String> {
        let device =
            pick_device(preferred_mic).ok_or_else(|| "No microphone available".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Failed getting input config: {e}"))?;
        let sample_rate = supported.sample_rate();
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        // ~4 seconds of lock-free ring buffer absorbs any brief thread scheduling jitter.
        let rb = HeapRb::<f32>::new(sample_rate as usize * 4);
        let (prod, samples) = rb.split();

        let lost = Arc::new(AtomicBool::new(false));
        let lost_cb = Arc::clone(&lost);
        let err_fn = move |err: cpal::Error| {
            if ends_stream(err.kind()) {
                lost_cb.store(true, Ordering::Release);
            }
        };

        let stream = match sample_format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, prod, err_fn)?,
            SampleFormat::F64 => build_stream::<f64>(&device, config, prod, err_fn)?,
            SampleFormat::U8 => build_stream::<u8>(&device, config, prod, err_fn)?,
            SampleFormat::I16 => build_stream::<i16>(&device, config, prod, err_fn)?,
            SampleFormat::U16 => build_stream::<u16>(&device, config, prod, err_fn)?,
            SampleFormat::I24 => build_stream::<cpal::I24>(&device, config, prod, err_fn)?,
            SampleFormat::I32 => build_stream::<i32>(&device, config, prod, err_fn)?,
            other => return Err(format!("Unsupported mic sample format: {other:?}")),
        };

        stream
            .play()
            .map_err(|e| format!("Failed starting mic stream: {e}"))?;

        let resampler = Resampler::new(sample_rate, TARGET_SAMPLE_RATE);
        Ok(Self { _stream: stream, samples, sample_rate, resampler, lost })
    }
}

pub struct ActiveCapture {
    stop_flag: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    levels: SharedLevels,
}

impl ActiveCapture {
    /// How often to look for the microphone again after losing it.
    const REOPEN_EVERY: Duration = Duration::from_millis(300);

    /// Starts capturing audio from the selected (or default) microphone, and keeps going until
    /// stopped: a microphone lost on the way is opened again.
    /// `on_chunk` receives reusable 16 kHz mono f32 slices on a dedicated drain thread.
    pub fn start<F>(
        preferred_mic: Option<&str>,
        levels: SharedLevels,
        mut on_chunk: F,
    ) -> Result<Self, String>
    where
        F: FnMut(&[f32]) + Send + 'static,
    {
        let first = MicStream::open(preferred_mic)?;
        let preferred = preferred_mic.map(str::to_string);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::new(AtomicBool::new(false));
        let stop_w = Arc::clone(&stop_flag);
        let disc_w = Arc::clone(&disconnected);
        let levels_w = levels.clone();

        let worker = thread::Builder::new()
            .name("typeless-audio".into())
            .spawn(move || {
                let mut mic = Some(first);
                let mut raw_buf = Vec::new();
                let mut resampled = Vec::with_capacity(TARGET_SAMPLE_RATE as usize / 8);
                let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);
                let mut tried_at = Instant::now();

                loop {
                    // Read before the samples, so none that came earlier are left behind.
                    let stopping = stop_w.load(Ordering::Acquire);
                    if let Some(m) = &mut mic {
                        let lost = m.lost.load(Ordering::Acquire);
                        raw_buf.clear();
                        raw_buf.extend(m.samples.pop_iter().take((m.sample_rate as usize / 20).max(512)));
                        if !raw_buf.is_empty() {
                            m.resampler.push(&raw_buf, &mut resampled);
                            if !resampled.is_empty() {
                                let (bands, rms) = analyzer.update(&resampled);
                                levels_w.set(&bands, rms);
                                levels_w.set_tone(&analyzer.tone);
                                on_chunk(&resampled);
                            }
                            continue;
                        }
                        if lost {
                            mic = None;
                            disc_w.store(true, Ordering::Relaxed);
                            levels_w.clear();
                        }
                    }
                    if stopping {
                        break;
                    }
                    if mic.is_none() && tried_at.elapsed() >= Self::REOPEN_EVERY {
                        mic = MicStream::open(preferred.as_deref()).ok();
                        disc_w.store(mic.is_none(), Ordering::Relaxed);
                        tried_at = Instant::now();
                    }
                    thread::sleep(Duration::from_millis(12));
                }
                levels_w.clear();
            })
            .map_err(|e| format!("Failed spawning audio drain thread: {e}"))?;

        Ok(Self {
            stop_flag,
            disconnected,
            worker: Some(worker),
            levels,
        })
    }

    pub fn was_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Relaxed)
    }

    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        self.levels.clear();
    }
}

impl Drop for ActiveCapture {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        self.levels.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_48k_to_16k_exact() {
        let input: Vec<f32> = vec![0.3, 0.3, 0.3, 0.6, 0.6, 0.6, -0.3, 0.0, 0.3];
        let mut out = Vec::new();
        Resampler::new(48_000, 16_000).push(&input, &mut out);
        assert_eq!(out.len(), 3);
        assert!((out[0] - 0.3).abs() < 1e-5);
        assert!((out[1] - 0.6).abs() < 1e-5);
        assert!(out[2].abs() < 1e-5);
    }

    #[test]
    fn resampling_in_pieces_leaves_no_seams() {
        for rate in [8_000, 44_100, 48_000, 96_000] {
            let input: Vec<f32> = (0..rate).map(|i| (TAU * 200.0 * i as f32 / rate as f32).sin()).collect();
            let mut whole = Vec::new();
            Resampler::new(rate, 16_000).push(&input, &mut whole);
            assert!(whole.len().abs_diff(16_000) <= 2, "{rate} Hz: {}", whole.len());

            let (mut resampler, mut pieces, mut out) = (Resampler::new(rate, 16_000), Vec::new(), Vec::new());
            let mut rest = &input[..];
            for len in [1, 2, 478, 7, 512].into_iter().cycle() {
                let (piece, after) = rest.split_at(len.min(rest.len()));
                resampler.push(piece, &mut out);
                pieces.extend_from_slice(&out);
                rest = after;
                if rest.is_empty() {
                    break;
                }
            }
            assert_eq!(pieces.len(), whole.len(), "{rate} Hz");
            assert!(pieces.iter().zip(&whole).all(|(a, b)| (a - b).abs() < 1e-3), "{rate} Hz");
        }
    }

    #[test]
    fn band_analyzer_reacts_to_sine_tone() {
        let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);
        let samples: Vec<f32> = (0..512)
            .map(|i| (TAU * 440.0 * i as f32 / TARGET_SAMPLE_RATE as f32).sin() * 0.4)
            .collect();
        let (bands, rms) = analyzer.update(&samples);
        assert!(rms > 0.2);
        // Band 3 is centered at 440 Hz and should dominate low/high extremes.
        assert!(bands[3] > bands[0]);
        assert!(bands[3] > bands[8]);
    }

    /// Syllable-like bursts of a vowel-ish tone stack at the given amplitude.
    fn peak_level(amp: f32) -> f32 {
        let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);
        let mut top = 0.0_f32;
        for chunk in 0..200 {
            let on = (chunk / 10) % 2 == 1;
            let samples: Vec<f32> = (0..256)
                .map(|i| {
                    let t = (chunk * 256 + i) as f32 / TARGET_SAMPLE_RATE as f32;
                    let voice: f32 = [180.0, 440.0, 1050.0].iter().map(|f| (TAU * f * t).sin()).sum();
                    let hiss = 0.0004 * (TAU * 5100.0 * t).sin();
                    hiss + if on { voice * amp / 3.0 } else { 0.0 }
                })
                .collect();
            let (bands, _) = analyzer.update(&samples);
            top = top.max(bands.iter().copied().fold(0.0, f32::max));
        }
        top
    }

    #[test]
    fn quiet_and_loud_voices_move_the_visuals_alike() {
        let (quiet, loud) = (peak_level(0.02), peak_level(0.5));
        assert!(quiet > 0.6, "quiet voice barely moves: {quiet}");
        assert!((quiet - loud).abs() < 0.25, "quiet {quiet} vs loud {loud}");
    }

    #[test]
    fn loudness_keeps_the_difference_between_syllables() {
        let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);
        let mut say = |amp: f32| {
            let mut level = 0.0;
            for chunk in 0..12 {
                let samples: Vec<f32> = (0..256)
                    .map(|i| (TAU * 440.0 * (chunk * 256 + i) as f32 / TARGET_SAMPLE_RATE as f32).sin() * amp)
                    .collect();
                level = analyzer.update(&samples).1;
            }
            level
        };
        for _ in 0..10 {
            say(0.1);
            say(0.0);
        }
        let (soft, usual, stressed) = (say(0.04), say(0.1), say(0.2));
        assert!(usual > soft + 0.2 && stressed > usual + 0.12, "{soft} {usual} {stressed}");
    }

    #[test]
    fn a_click_does_not_make_the_speech_after_it_look_quiet() {
        let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);
        let mut play = |amp: f32, chunks: usize| {
            let mut level = 0.0;
            for _ in 0..chunks {
                let samples: Vec<f32> =
                    (0..256).map(|i| (TAU * 500.0 * i as f32 / TARGET_SAMPLE_RATE as f32).sin() * amp).collect();
                level = analyzer.update(&samples).1;
            }
            level
        };
        play(0.0, 5);
        play(0.7, 2);
        play(0.0, 5);
        let after = play(0.05, 5);
        assert!(after > 0.5, "speech after a click: {after}");
    }

    #[test]
    fn tone_tells_low_middle_and_high_sounds_apart() {
        for (part, freq) in [(0, 180.0), (1, 900.0), (2, 5000.0)] {
            let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);
            let samples: Vec<f32> =
                (0..1024).map(|i| (TAU * freq * i as f32 / TARGET_SAMPLE_RATE as f32).sin() * 0.2).collect();
            analyzer.update(&samples);
            assert!(analyzer.tone[part] > 0.5, "{freq} Hz: {:?}", analyzer.tone);
        }
    }

    #[test]
    fn a_glitch_does_not_end_the_recording() {
        for kind in [ErrorKind::Xrun, ErrorKind::DeviceChanged, ErrorKind::RealtimeDenied] {
            assert!(!ends_stream(kind), "{kind:?}");
        }
        for kind in [ErrorKind::DeviceNotAvailable, ErrorKind::StreamInvalidated] {
            assert!(ends_stream(kind), "{kind:?}");
        }
    }

    #[test]
    fn room_noise_stays_flat() {
        assert!(peak_level(0.0) < 0.05);
    }
}
