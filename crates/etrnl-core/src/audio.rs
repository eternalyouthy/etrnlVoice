use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, StreamConfig};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Producer, Split};

pub const LEVEL_BANDS: usize = 9;
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Shared lock-free 9-band visualizer levels (0.0..=1.0 stored as f32 bits).
#[derive(Clone)]
pub struct SharedLevels {
    bands: Arc<[AtomicU32; LEVEL_BANDS]>,
    rms: Arc<AtomicU32>,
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

pub fn resample_into(input: &[f32], src_rate: u32, dst_rate: u32, out: &mut Vec<f32>) {
    out.clear();
    if input.is_empty() {
        return;
    }
    if src_rate == dst_rate {
        out.extend_from_slice(input);
        return;
    }
    // Fast exact 3:1 average for the most common 48 kHz -> 16 kHz microphone path.
    if src_rate == dst_rate * 3 {
        let n = input.len() / 3;
        out.reserve(n);
        for chunk in input.chunks_exact(3) {
            out.push((chunk[0] + chunk[1] + chunk[2]) * (1.0 / 3.0));
        }
        return;
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    out.reserve(out_len);
    let last = input.len() - 1;
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = input[idx.min(last)];
        let b = input[(idx + 1).min(last)];
        out.push(a + (b - a) * frac);
    }
}

/// Lightweight 9-band Goertzel energy analyzer for smooth voice waveform bars.
pub struct BandAnalyzer {
    coeffs: [f32; LEVEL_BANDS],
    smoothed: [f32; LEVEL_BANDS],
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

    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let coeffs = std::array::from_fn(|i| 2.0 * (TAU * Self::FREQS[i] / sr).cos());
        Self {
            coeffs,
            smoothed: [0.0; LEVEL_BANDS],
        }
    }

    pub fn update(&mut self, samples_16k: &[f32]) -> ([f32; LEVEL_BANDS], f32) {
        if samples_16k.is_empty() {
            for s in &mut self.smoothed {
                *s *= 0.8;
            }
            return (self.smoothed, 0.0);
        }

        let n = samples_16k.len().min(512);
        let slice = &samples_16k[samples_16k.len() - n..];

        let mut sum_sq = 0.0_f32;
        for &x in slice {
            sum_sq += x * x;
        }
        let rms = (sum_sq / n as f32).sqrt();
        let norm_rms = ((rms * 11.0).clamp(0.0, 1.0)).powf(0.75);

        let inv_n = 1.0 / n as f32;
        for band in 0..LEVEL_BANDS {
            let c = self.coeffs[band];
            let mut s1 = 0.0_f32;
            let mut s2 = 0.0_f32;
            for &x in slice {
                let s0 = x + c * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0);
            let mag = power.sqrt() * inv_n * 2.0;
            // Weight higher vocal formants slightly so the pill looks balanced during speech.
            let gain = 7.0 + band as f32 * 1.15;
            let raw = (mag * gain + norm_rms * 0.28).clamp(0.0, 1.0).powf(0.72);
            let alpha = if raw > self.smoothed[band] { 0.58 } else { 0.24 };
            self.smoothed[band] = self.smoothed[band] * (1.0 - alpha) + raw * alpha;
        }

        (self.smoothed, norm_rms)
    }
}

pub struct ActiveCapture {
    stop_flag: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    levels: SharedLevels,
}

impl ActiveCapture {
    /// Starts capturing audio from the selected (or default) microphone.
    /// `on_chunk` receives reusable 16 kHz mono f32 slices on a dedicated drain thread.
    pub fn start<F>(
        preferred_mic: Option<&str>,
        levels: SharedLevels,
        mut on_chunk: F,
    ) -> Result<Self, String>
    where
        F: FnMut(&[f32]) + Send + 'static,
    {
        let device =
            pick_device(preferred_mic).ok_or_else(|| "No microphone available".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Failed getting input config: {e}"))?;
        let sample_rate = supported.sample_rate();
        let channels = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        // ~4 seconds of lock-free ring buffer absorbs any brief thread scheduling jitter.
        let rb = HeapRb::<f32>::new(sample_rate as usize * 4);
        let (mut prod, mut cons) = rb.split();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::new(AtomicBool::new(false));
        let disc_cb = Arc::clone(&disconnected);

        let err_fn = move |_err| {
            disc_cb.store(true, Ordering::Relaxed);
        };

        let inv_ch = 1.0 / channels.max(1) as f32;
        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        for frame in data.chunks_exact(channels) {
                            let mut sum = 0.0_f32;
                            for &s in frame {
                                sum += s;
                            }
                            let _ = prod.try_push((sum * inv_ch).clamp(-1.0, 1.0));
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening f32 mic stream: {e}"))?,
            SampleFormat::I16 => device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        for frame in data.chunks_exact(channels) {
                            let mut sum = 0.0_f32;
                            for s in frame {
                                sum += s.to_sample::<f32>();
                            }
                            let _ = prod.try_push((sum * inv_ch).clamp(-1.0, 1.0));
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening i16 mic stream: {e}"))?,
            SampleFormat::U16 => device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        for frame in data.chunks_exact(channels) {
                            let mut sum = 0.0_f32;
                            for s in frame {
                                sum += s.to_sample::<f32>();
                            }
                            let _ = prod.try_push((sum * inv_ch).clamp(-1.0, 1.0));
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening u16 mic stream: {e}"))?,
            other => return Err(format!("Unsupported mic sample format: {other:?}")),
        };

        stream
            .play()
            .map_err(|e| format!("Failed starting mic stream: {e}"))?;

        let stop_w = Arc::clone(&stop_flag);
        let disc_w = Arc::clone(&disconnected);
        let levels_w = levels.clone();

        let worker = thread::Builder::new()
            .name("etrnl-audio".into())
            .spawn(move || {
                let _stream = stream;
                let mut raw_buf = Vec::with_capacity(sample_rate as usize / 8);
                let mut resampled = Vec::with_capacity(TARGET_SAMPLE_RATE as usize / 8);
                let mut analyzer = BandAnalyzer::new(TARGET_SAMPLE_RATE);

                loop {
                    raw_buf.clear();
                    for s in cons.pop_iter() {
                        raw_buf.push(s);
                        if raw_buf.len() >= (sample_rate as usize / 20).max(512) {
                            break;
                        }
                    }

                    if !raw_buf.is_empty() {
                        resample_into(&raw_buf, sample_rate, TARGET_SAMPLE_RATE, &mut resampled);
                        if !resampled.is_empty() {
                            let (bands, rms) = analyzer.update(&resampled);
                            levels_w.set(&bands, rms);
                            on_chunk(&resampled);
                        }
                        continue;
                    }

                    if stop_w.load(Ordering::Acquire) || disc_w.load(Ordering::Acquire) {
                        // Drain any tail samples remaining in the ring buffer.
                        raw_buf.extend(cons.pop_iter());
                        if !raw_buf.is_empty() {
                            resample_into(&raw_buf, sample_rate, TARGET_SAMPLE_RATE, &mut resampled);
                            if !resampled.is_empty() {
                                on_chunk(&resampled);
                            }
                        }
                        break;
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
        resample_into(&input, 48_000, 16_000, &mut out);
        assert_eq!(out.len(), 3);
        assert!((out[0] - 0.3).abs() < 1e-5);
        assert!((out[1] - 0.6).abs() < 1e-5);
        assert!(out[2].abs() < 1e-5);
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
}
