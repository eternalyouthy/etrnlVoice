//! What the voice looks like: how levels turn into movement, and the styles that draw it.

use std::collections::VecDeque;
use std::f32::consts::TAU;

use tiny_skia::{
    FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder, Pixmap, Point,
    SpreadMode, Stroke, Transform,
};

use crate::audio::TONE_PARTS;
use crate::backdrop::Backdrop;
use crate::overlay::{Accent, AccentTime, CANVAS_LOGICAL_W, rgba};
use crate::state::OverlayStyle;

/// Length of every style, centred on the canvas. Logical px, like all sizes here.
pub(crate) const FIELD_W: f32 = 484.0;
/// Nothing the voice draws goes further than this from the middle line, halo aside.
const REACH: f32 = 26.0;

/// Value that chases its target like a critically damped spring: no overshoot and no sudden
/// changes of speed, however jumpy the target is.
#[derive(Clone, Copy, Default)]
struct Spring {
    value: f32,
    speed: f32,
}

impl Spring {
    fn step(&mut self, target: f32, dt: f32) {
        // Rises within a syllable and sinks between two of them.
        let omega = if target > self.value { 38.0 } else { 20.0 };
        let gap = self.value - target;
        let push = (self.speed + omega * gap) * dt;
        let decay = (-omega * dt).exp();
        self.value = (target + (gap + push) * decay).max(0.0);
        self.speed = (self.speed - omega * push) * decay;
    }
}

const STRINGS: usize = 3;

/// Turns the voice into the movement of the strings. The voice enters on the right and streams to
/// the left, so the string shows what was just said. Each part of the sound has a wave of its own:
/// low is long, high is short, so every sound bends the strings into another shape.
#[derive(Clone, Default)]
pub(crate) struct VoiceMotion {
    /// Per part of the sound: low, middle, high.
    springs: [Spring; TONE_PARTS],
    past: [History; TONE_PARTS],
    /// Loudness a beat behind the strings, and slower still.
    pub glow: f32,
    swell: f32,
    /// Loudness with its syllables intact, for the styles that show the past.
    quick: f32,
    history: History,
    clock: f32,
}

impl VoiceMotion {
    /// A listening string is never dead still.
    const IDLE: f32 = 0.03;
    /// Seconds a sound takes from the right end to the left one.
    const RUN: f32 = 1.7;
    /// Waves along the whole string, per part.
    const TURNS: [f32; TONE_PARTS] = [3.6, 6.3, 12.0];
    /// How much of the present is felt along the whole string at once, not only where it enters.
    const LIVE: f32 = 0.35;

    /// `voice` is (tone, loudness), or `None` when nothing is being recorded.
    pub fn advance(&mut self, dt: f32, voice: Option<([f32; TONE_PARTS], f32)>) {
        // The tone is in shares of power; their roots are the heights of the waves.
        let mut targets = voice.map_or([0.0; TONE_PARTS], |(tone, loudness)| tone.map(|t| t.sqrt() * loudness));
        if voice.is_some() {
            targets[0] = targets[0].max(Self::IDLE);
        }
        for ((spring, past), target) in self.springs.iter_mut().zip(&mut self.past).zip(targets) {
            spring.step(target, dt);
            past.advance(dt, spring.value);
        }
        let loudness = voice.map_or(0.0, |(_, l)| l.clamp(0.0, 1.0));
        let chase = |v: &mut f32, target: f32, up: f32, down: f32| {
            *v += (target - *v) * (1.0 - (-dt / if target > *v { up } else { down }).exp());
        };
        chase(&mut self.quick, loudness, 0.03, 0.07);
        chase(&mut self.swell, loudness, 0.09, 0.25);
        self.history.advance(dt, self.quick);
        self.clock += dt;
        self.glow += (self.level() - self.glow) * (1.0 - (-dt * 7.0).exp());
    }

    fn level(&self) -> f32 {
        self.springs.iter().map(|s| s.value * s.value).sum::<f32>().sqrt().min(1.0)
    }

    /// Vertical offset (logical px) of string `k` at `u` in 0..=1 along its length.
    fn offset(&self, u: f32, k: usize) -> f32 {
        // The front string carries the whole sound, the second mostly its low part.
        const SWING: [[f32; TONE_PARTS]; STRINGS] = [[1.0, 0.9, 0.7], [0.85, 0.5, 0.25], [0.7, 0.8, 0.5]];
        // Far enough apart that one string is always bent while another crosses the middle line.
        const LAG: [f32; STRINGS] = [0.0, 1.0, 2.4];
        // Opens right where the voice enters, and settles on the way out.
        let env = smooth((1.0 - u) / 0.13) * smooth(u / 0.4);
        let age = (1.0 - u) * Self::RUN;
        let wave: f32 = (0..TONE_PARTS)
            .map(|p| {
                let (then, now) = (self.past[p].at(age), self.springs[p].value);
                let level = then + (now - then) * Self::LIVE;
                // Moves together with the loudness, so each syllable keeps its shape.
                let turn = Self::TURNS[p] * (self.clock - age) / Self::RUN;
                SWING[k][p] * level * (TAU * turn + LAG[k]).sin()
            })
            .sum();
        // Bends towards the limit instead of being cut off there.
        REACH * env * (0.9 * wave).tanh()
    }
}

/// The last seconds of the voice, kept on a fixed time grid so frame rate does not matter.
#[derive(Clone, Default)]
struct History {
    samples: VecDeque<f32>,
    /// Seconds since the newest sample.
    ahead: f32,
    last: f32,
}

impl History {
    const STEP: f32 = 0.01;
    const KEEP: usize = 640;

    fn advance(&mut self, dt: f32, level: f32) {
        let mut left = self.ahead + dt;
        while left >= Self::STEP {
            left -= Self::STEP;
            let share = (1.0 - left / dt).clamp(0.0, 1.0);
            self.samples.push_front(self.last + (level - self.last) * share);
        }
        self.samples.truncate(Self::KEEP);
        self.ahead = left;
        self.last = level;
    }

    /// Level `age` seconds ago; silence before the recording began.
    fn at(&self, age: f32) -> f32 {
        let sample = |i: usize| self.samples.get(i).copied().unwrap_or(0.0);
        let at = (age - self.ahead) / Self::STEP;
        if at < 0.0 {
            let share = (age / self.ahead.max(1e-6)).clamp(0.0, 1.0);
            return self.last + (sample(0) - self.last) * share;
        }
        let i = at as usize;
        sample(i) + (sample(i + 1) - sample(i)) * (at - i as f32)
    }

    fn soft_at(&self, age: f32) -> f32 {
        (self.at(age - 0.04) + 2.0 * self.at(age) + self.at(age + 0.04)) * 0.25
    }
}

/// Smooth curve through the middles between neighbouring points, so no corners show at any DPI.
fn trace(pb: &mut PathBuilder, points: impl Iterator<Item = (f32, f32)>) {
    let mut prev: Option<(f32, f32)> = None;
    for (x, y) in points {
        match prev {
            None if pb.is_empty() => pb.move_to(x, y),
            None => pb.line_to(x, y),
            Some((px, py)) => pb.quad_to(px, py, (px + x) * 0.5, (py + y) * 0.5),
        }
        prev = Some((x, y));
    }
    if let Some((x, y)) = prev {
        pb.line_to(x, y);
    }
}

pub(crate) fn round_stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|k| (a[k] as f32 + (b[k] as f32 - a[k] as f32) * t).round() as u8)
}

fn luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32) / 255.0
}

/// Text in the accent: bright over a dark background, deep over a light one. `light` is that of
/// the backdrop.
pub(crate) fn text_ink(accent: Accent, u: f32, time: AccentTime, light: f32) -> [u8; 3] {
    mix(bright_tint(accent, [0x74, 0x94, 0xFF], u, time), deep_tint(accent, INK, u, time), light)
}

/// A colour for a dark background that must not pass for white. The same shade in cyan or yellow is
/// far brighter than in blue; taking the excess mostly from the weakest channel makes it vivid
/// rather than dull.
fn bright_tint(accent: Accent, blue: [u8; 3], u: f32, time: AccentTime) -> [u8; 3] {
    let rgb = accent.tint(blue, u, time);
    let excess = ((luma(rgb) - 0.70) * 255.0).max(0.0);
    let (max, min) = (rgb.into_iter().max().unwrap_or(0) as f32, rgb.into_iter().min().unwrap_or(0) as f32);
    rgb.map(|c| {
        let weakness = (max - c as f32) / (max - min).max(1.0);
        (c as f32 - excess * (0.35 + weakness)).max(0.0).round() as u8
    })
}

/// A colour that has to stand out from white. The design's blues do; the same shade in yellow or
/// green is far brighter and would vanish, so it is darkened to about the lightness of the blue.
fn deep_tint(accent: Accent, blue: [u8; 3], u: f32, time: AccentTime) -> [u8; 3] {
    let rgb = accent.tint(blue, u, time);
    let limit = luma(blue) * 1.15 + 0.05;
    let share = (limit / luma(rgb).max(1e-3)).min(1.0);
    rgb.map(|c| (c as f32 * share).round() as u8)
}

// The design's colours, drawn over a dark background. None comes near white: on a picture that
// reads as a patch of its own instead of the accent ...
const BLUE: [u8; 3] = [0x1C, 0x48, 0xF5];
const SKY: [u8; 3] = [0x3D, 0x68, 0xFF];
const BRIGHT: [u8; 3] = [0x70, 0x90, 0xFF];
// ... and their counterparts over a light one, where the brightest becomes the deepest.
const PALE: [u8; 3] = [0x48, 0x6E, 0xFF];
const MID: [u8; 3] = [0x26, 0x50, 0xF5];
const INK: [u8; 3] = [0x12, 0x34, 0xD2];

/// Colour over dark, colour over light.
type Pair = ([u8; 3], [u8; 3]);
const BACK: Pair = (BLUE, PALE);
const BODY: Pair = (SKY, MID);
const FRONT: Pair = (BRIGHT, INK);

/// Where a style is drawn, and in what light.
pub(crate) struct Stage<'a> {
    pub pixmap: &'a mut Pixmap,
    pub cx: f32,
    pub cy: f32,
    pub scale: f32,
    pub alpha: f32,
    pub accent: Accent,
    pub time: AccentTime,
    pub backdrop: &'a Backdrop,
}

impl Stage<'_> {
    fn x(&self, u: f32) -> f32 {
        self.cx + (u - 0.5) * FIELD_W * self.scale
    }

    fn light(&self, u: f32) -> f32 {
        self.backdrop.light(0.5 + (u - 0.5) * FIELD_W / CANVAS_LOGICAL_W)
    }

    fn ink(&self, u: f32, (dark, light): Pair) -> [u8; 3] {
        let dark = bright_tint(self.accent, dark, u, self.time);
        mix(dark, deep_tint(self.accent, light, u, self.time), self.light(u))
    }

    /// Horizontal gradient from `u0` to `u1`; `at` gives the colour and alpha for a place in the
    /// field and for the share of the way from `u0` to `u1`.
    fn paint(&self, u0: f32, u1: f32, at: impl Fn(f32, f32) -> ([u8; 3], f32)) -> Paint<'static> {
        const STOPS: usize = 24;
        let stops = (0..=STOPS)
            .map(|i| {
                let t = i as f32 / STOPS as f32;
                let (rgb, a) = at(u0 + (u1 - u0) * t, t);
                GradientStop::new(t, rgba(rgb, a * self.alpha))
            })
            .collect();
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(self.x(u0), 0.0),
            Point::from_xy(self.x(u1), 0.0),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            paint.shader = shader;
        }
        paint
    }

    /// One colour pair along the whole field, fading out at both ends. Alphas: over dark, over light.
    fn line_paint(&self, pair: Pair, (dark_a, light_a): (f32, f32)) -> Paint<'static> {
        self.paint(0.0, 1.0, |u, _| {
            let ends = smooth(u / 0.16) * smooth((1.0 - u) / 0.08);
            (self.ink(u, pair), (dark_a + (light_a - dark_a) * self.light(u)) * ends)
        })
    }

    fn fill(&mut self, path: Option<Path>, paint: &Paint) {
        if let Some(path) = path {
            self.pixmap.fill_path(&path, paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    fn stroke(&mut self, path: Option<Path>, paint: &Paint, width: f32) {
        if let Some(path) = path {
            let stroke = round_stroke(width * self.scale);
            self.pixmap.stroke_path(&path, paint, &stroke, Transform::identity(), None);
        }
    }

    /// Upright bar with round ends around the middle line.
    fn bar(&mut self, u: f32, height: f32, width: f32, rgb: [u8; 3], alpha: f32) {
        let half = ((height - width) * 0.5).max(0.01) * self.scale;
        let mut pb = PathBuilder::new();
        pb.move_to(self.x(u), self.cy - half);
        pb.line_to(self.x(u), self.cy + half);
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        paint.set_color(rgba(rgb, alpha * self.alpha));
        self.stroke(pb.finish(), &paint, width);
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(crate) fn draw_voice(stage: &mut Stage, style: OverlayStyle, motion: &VoiceMotion) {
    match style {
        OverlayStyle::Wave => draw_wave(stage, motion),
        OverlayStyle::Tape => draw_tape(stage, motion),
        OverlayStyle::Silhouette => draw_silhouette(stage, motion),
        OverlayStyle::Bars => draw_bars(stage, motion),
        OverlayStyle::Beam => draw_beam(stage, motion),
    }
}

/// Three strings moving as one ribbon.
fn draw_wave(stage: &mut Stage, motion: &VoiceMotion) {
    const STEPS: usize = 96;
    let points: [Vec<(f32, f32)>; STRINGS] = std::array::from_fn(|k| {
        (0..=STEPS)
            .map(|i| {
                let u = i as f32 / STEPS as f32;
                (stage.x(u), stage.cy + motion.offset(u, k) * stage.scale)
            })
            .collect()
    });
    // Sheer light between the strings: this is what makes three lines one body.
    for (k, pair, alphas) in [(2, BACK, (0.42, 0.30)), (1, BODY, (0.28, 0.20))] {
        let mut pb = PathBuilder::new();
        trace(&mut pb, points[0].iter().copied());
        trace(&mut pb, points[k].iter().rev().copied());
        pb.close();
        let paint = stage.line_paint(pair, alphas);
        stage.fill(pb.finish(), &paint);
    }
    // Back to front. The front string sits on a soft halo.
    for (k, pair, alphas, width) in [
        (2, BACK, (1.0, 1.0), 1.8),
        (1, BODY, (1.0, 1.0), 1.8),
        (0, (BLUE, MID), (0.24, 0.10), 8.0),
        (0, BODY, (0.32, 0.16), 4.2),
        (0, FRONT, (1.0, 1.0), 2.6),
    ] {
        let mut pb = PathBuilder::new();
        trace(&mut pb, points[k].iter().copied());
        let paint = stage.line_paint(pair, alphas);
        stage.stroke(pb.finish(), &paint, width);
    }
}

/// Bars that appear on the right and travel left; each keeps the loudness it was born with.
fn draw_tape(stage: &mut Stage, motion: &VoiceMotion) {
    const PITCH: f32 = 5.0;
    const PERIOD: f32 = 0.06;
    let since_last = motion.clock % PERIOD;
    for i in 0.. {
        let age = since_last + i as f32 * PERIOD;
        let from_right = 2.0 + age / PERIOD * PITCH;
        if from_right > FIELD_W {
            break;
        }
        let u = 1.0 - from_right / FIELD_W;
        let level = motion.history.at(age);
        let grown = 1.0 - (1.0 - (age / 0.16).min(1.0)).powi(3);
        let fresh = (1.0 - age / 1.6).max(0.0);
        let rgb = mix(stage.ink(u, BODY), stage.ink(u, FRONT), fresh);
        let alpha = (u * FIELD_W / 70.0).min(1.0) * (0.45 + 0.55 * (level * 2.0).min(1.0));
        stage.bar(u, 2.5 + 32.0 * level * grown, 2.5, rgb, alpha * grown);
    }
}

/// The same history as one solid mirrored shape.
fn draw_silhouette(stage: &mut Stage, motion: &VoiceMotion) {
    const SPEED: f32 = 95.0;
    const STEPS: usize = 161;
    let edge: Vec<(f32, f32)> = (0..=STEPS)
        .map(|i| {
            let u = i as f32 / STEPS as f32;
            let from_right = (1.0 - u) * FIELD_W;
            let level = motion.history.soft_at(from_right / SPEED);
            let tip = (from_right / 22.0).min(1.0).sqrt();
            (stage.x(u), (0.9 + 17.0 * level * tip) * stage.scale)
        })
        .collect();
    let cy = stage.cy;
    let mut pb = PathBuilder::new();
    trace(&mut pb, edge.iter().map(|&(x, h)| (x, cy - h)));
    trace(&mut pb, edge.iter().rev().map(|&(x, h)| (x, cy + h)));
    pb.close();
    let paint = stage.paint(0.0, 1.0, |u, _| {
        let (back, body, front) = (stage.ink(u, BACK), stage.ink(u, BODY), stage.ink(u, FRONT));
        let rgb = if u < 0.7 {
            mix(back, body, smooth((u - 0.2) / 0.5))
        } else {
            mix(body, front, (u - 0.7) / 0.3)
        };
        (rgb, smooth(u / 0.22) * (0.85 + 0.15 * u))
    });
    stage.fill(pb.finish(), &paint);
}

/// Bars that stand still while loudness runs through them from the middle outwards.
fn draw_bars(stage: &mut Stage, motion: &VoiceMotion) {
    const PITCH: f32 = 7.0;
    const SIDE: i32 = (FIELD_W * 0.5 / PITCH) as i32;
    for i in -SIDE..=SIDE {
        let d = i.abs() as f32 / SIDE as f32;
        let level = motion.history.soft_at(d * 0.75) * (1.0 - 0.55 * d * d);
        let lit = (level * 1.5).min(1.0);
        let u = 0.5 + i as f32 * PITCH / FIELD_W;
        let rgb = mix(stage.ink(u, BODY), stage.ink(u, FRONT), lit * (1.0 - d));
        stage.bar(u, 3.0 + 32.0 * level, 3.0, rgb, (0.4 + 0.6 * lit) * (1.0 - 0.6 * d * d));
    }
}

/// A single line of light, as wide as the voice is loud.
fn draw_beam(stage: &mut Stage, motion: &VoiceMotion) {
    let level = motion.swell;
    let width = 26.0 + 410.0 * (level * 1.25).min(1.0);
    let half_u = width * 0.5 / FIELD_W;
    let half = width * 0.5 * stage.scale;
    let core = 2.5 + 2.5 * level;
    // A close halo, then the light itself.
    for (alpha, thick) in [(0.16, core + 9.0), (0.26, core + 4.0), (1.0, core)] {
        let paint = stage.paint(0.5 - half_u, 0.5 + half_u, |u, t| {
            let inner = 1.0 - (t - 0.5).abs() * 2.0;
            let rgb = mix(stage.ink(u, BODY), stage.ink(u, FRONT), smooth(inner * 1.2));
            (rgb, smooth(inner * 2.2) * alpha)
        });
        let mut pb = PathBuilder::new();
        pb.move_to(stage.cx - half, stage.cy);
        pb.line_to(stage.cx + half, stage.cy);
        stage.stroke(pb.finish(), &paint, thick);
    }
}

/// A ripple gliding right to left once per cycle, the way the voice went, whatever the style.
pub(crate) fn draw_processing(stage: &mut Stage, progress: f32) {
    const STEPS: usize = 96;
    /// Half the length of the ripple, as a share of the field.
    const SPREAD: f32 = 0.17;
    const HEIGHT: f32 = 10.0;
    let middle = 1.0 + SPREAD - (1.0 + 2.0 * SPREAD) * progress;
    let near = |u: f32| smooth(1.0 - (u - middle).abs() / SPREAD);
    let line = |stage: &Stage| {
        let mut pb = PathBuilder::new();
        trace(&mut pb, (0..=STEPS).map(|i| {
            let u = i as f32 / STEPS as f32;
            let y = HEIGHT * near(u) * (TAU * (u - middle) / (SPREAD * 0.75)).cos();
            (stage.x(u), stage.cy + y * stage.scale)
        }));
        pb.finish()
    };
    let rest = stage.line_paint(BODY, (0.55, 0.55));
    stage.stroke(line(stage), &rest, 2.0);
    // The ripple itself is lit, on a soft halo.
    for (pair, alpha, width) in [((BLUE, MID), 0.30, 9.0), (BODY, 0.45, 5.0), (FRONT, 1.0, 3.0)] {
        let paint = stage.paint(0.0, 1.0, |u, _| {
            let ends = smooth(u.min(1.0 - u) / 0.06);
            (stage.ink(u, pair), alpha * near(u) * ends)
        });
        stage.stroke(line(stage), &paint, width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOWEL: [f32; TONE_PARTS] = [0.6, 0.3, 0.1];

    /// Runs the motion at 60 fps on a steady voice and returns it with the largest offset seen.
    fn speak(motion: &mut VoiceMotion, level: Option<f32>, secs: f32) -> f32 {
        let mut peak = 0.0_f32;
        for _ in 0..(secs * 60.0) as usize {
            motion.advance(1.0 / 60.0, level.map(|l| (VOWEL, l)));
            for i in 0..=100 {
                peak = peak.max(motion.offset(i as f32 / 100.0, 0).abs());
            }
        }
        peak
    }

    #[test]
    fn strings_follow_the_voice_and_stay_inside_the_pill() {
        let mut m = VoiceMotion::default();
        assert!(speak(&mut m, Some(0.0), 2.0) < 1.0, "silence should barely stir the strings");
        let quiet = speak(&mut m, Some(0.4), 2.0);
        let loud = speak(&mut m, Some(1.0), 2.0);
        assert!(quiet > 3.5 && loud > quiet * 2.0, "quiet {quiet}px, loud {loud}px");
        // Even shouting keeps the whole line, stroke included, inside the pill.
        assert!(loud <= REACH, "loud {loud}px");
        speak(&mut m, None, VoiceMotion::RUN + 0.5);
        assert!(speak(&mut m, None, 0.1) < 0.1, "strings should come to rest");
    }

    #[test]
    fn a_jumpy_level_never_jerks_the_strings() {
        let mut m = VoiceMotion::default();
        let mut prev = 0.0;
        for i in 0..240 {
            let level = if (i / 2) % 2 == 0 { 1.0 } else { 0.1 };
            m.advance(1.0 / 60.0, Some((VOWEL, level)));
            let now = m.level();
            assert!((now - prev).abs() < 0.25, "level jumped by {} in one frame", now - prev);
            prev = now;
        }
    }

    #[test]
    fn different_sounds_bend_the_strings_differently() {
        // How often the front string crosses the middle line.
        let crossings = |tone: [f32; TONE_PARTS]| {
            let mut m = VoiceMotion::default();
            for _ in 0..60 {
                m.advance(1.0 / 60.0, Some((tone, 0.7)));
            }
            let ys: Vec<f32> = (1..200).map(|i| m.offset(i as f32 / 200.0, 0)).collect();
            ys.windows(2).filter(|w| w[0] * w[1] < 0.0).count()
        };
        let (low, mid, high) =
            (crossings([1.0, 0.0, 0.0]), crossings([0.0, 1.0, 0.0]), crossings([0.0, 0.0, 1.0]));
        assert!(low < mid && mid < high, "{low} {mid} {high}");
    }

    #[test]
    fn the_voice_streams_to_the_left() {
        let mut m = VoiceMotion::default();
        for _ in 0..120 {
            m.advance(1.0 / 60.0, Some((VOWEL, 0.7)));
        }
        // The same picture later, a little further left; both places are clear of the ends.
        let at = |m: &VoiceMotion, shift: f32| -> Vec<f32> {
            (0..60).map(|i| m.offset(0.5 + i as f32 / 200.0 + shift, 0)).collect()
        };
        let before = at(&m, 0.0);
        for _ in 0..6 {
            m.advance(1.0 / 60.0, Some((VOWEL, 0.7)));
        }
        let gap = |after: Vec<f32>| before.iter().zip(after).map(|(a, b)| (a - b).abs()).sum::<f32>() / 60.0;
        let (left, right) = (gap(at(&m, -0.1 / VoiceMotion::RUN)), gap(at(&m, 0.1 / VoiceMotion::RUN)));
        assert!(left < 0.5 && right > 4.0, "off by {left}px to the left, {right}px to the right");
    }

    #[test]
    fn a_syllable_enters_on_the_right_and_leaves_on_the_left() {
        let mut m = VoiceMotion::default();
        let mut say = |level: f32, secs: f32| {
            for _ in 0..(secs * 60.0) as usize {
                m.advance(1.0 / 60.0, Some((VOWEL, level)));
            }
            let height = |from: usize| {
                (from..from + 30)
                    .flat_map(|i| (0..STRINGS).map(move |k| (i, k)))
                    .map(|(i, k)| m.offset(i as f32 / 100.0, k).abs())
                    .fold(0.0, f32::max)
            };
            (height(20), height(65))
        };
        let (left, right) = say(0.9, 0.3);
        assert!(right > 8.0 && right > left * 1.3 && left > 3.0, "syllable begins: {left} {right}");
        let (left, right) = say(0.0, 0.7);
        assert!(left > right * 2.0, "syllable passed: {left} {right}");
    }

    #[test]
    fn history_does_not_depend_on_the_frame_rate() {
        let record = |fps: usize| {
            let mut h = History::default();
            for i in 1..=fps * 2 {
                h.advance(1.0 / fps as f32, i as f32 / (fps * 2) as f32);
            }
            h
        };
        let (slow, fast) = (record(40), record(144));
        for age in [0.0, 0.013, 0.25, 1.0, 1.7] {
            let want = 1.0 - age / 2.0;
            assert!((slow.at(age) - want).abs() < 0.01 && (fast.at(age) - want).abs() < 0.01, "at {age}");
        }
        assert_eq!(fast.at(5.0), 0.0);
    }

    #[test]
    fn a_tape_bar_keeps_its_height_while_it_travels() {
        let mut m = VoiceMotion::default();
        for i in 0..120 {
            let level = if (i / 12) % 2 == 0 { 0.8 } else { 0.1 };
            m.advance(1.0 / 60.0, Some((VOWEL, level)));
        }
        let before = m.history.at(0.5);
        for _ in 0..30 {
            m.advance(1.0 / 60.0, Some((VOWEL, 0.5)));
        }
        assert!((m.history.at(1.0) - before).abs() < 0.02);
    }

    #[test]
    fn every_accent_stays_visible_on_white() {
        for hue in 0..360 {
            let accent = Accent { hue: hue as f32, ..Accent::default() };
            let rgb = deep_tint(accent, INK, 0.5, AccentTime::default());
            assert!(luma(rgb) < 0.4, "hue {hue}: {rgb:?}");
            let bright = text_ink(accent, 0.5, AccentTime::default(), 0.0);
            let vividness = bright.iter().max().unwrap() - bright.iter().min().unwrap();
            assert!(vividness > 135, "hue {hue}: {bright:?} looks white");
            let on_dark = luma(bright);
            let on_light = luma(text_ink(accent, 0.5, AccentTime::default(), 1.0));
            assert!(on_dark > 0.45 && on_light < 0.4, "hue {hue}: {on_dark} on dark, {on_light} on light");
        }
    }
}
