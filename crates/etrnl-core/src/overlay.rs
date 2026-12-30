use std::f32::consts::TAU;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fontdue::{Font, FontSettings};
use tiny_skia::{
    BlendMode, Color, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, Point, Rect, SpreadMode, Transform,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetMonitorInfoW, HBITMAP, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST,
    MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, RegisterClassW, SPI_GETCLIENTAREAANIMATION,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
    SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WM_APP, WM_QUIT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::audio::SharedLevels;
use crate::backdrop::{Area, Backdrop, BackdropWatcher};
use crate::state::{
    AccentMode, DEFAULT_ACCENT_HUE, DEFAULT_ACCENT_HUE2, OverlayPosition, OverlayStyle, UserSettings,
};
use crate::visual::{FIELD_W, Stage, VoiceMotion, draw_processing, draw_voice, round_stroke, text_inks};

const WM_OVERLAY_UPDATE: u32 = WM_APP + 17;
/// Screens faster than this get a frame every second (third, ...) refresh.
const TARGET_FPS: f32 = 75.0;

// Logical px. Everything outside the drawing is transparent.
pub const CANVAS_LOGICAL_W: f32 = 660.0;
pub const CANVAS_LOGICAL_H: f32 = 132.0;
/// From the edge of the screen to the middle line.
const EDGE_GAP: f32 = 50.0;
const TIMER_GAP: f32 = 9.0;
const TIMER_PX: f32 = 14.5;
const LABEL_PX: f32 = 15.0;
const OUTLINE: f32 = 1.7;
/// How often to check what is behind the overlay.
const BACKDROP_EVERY: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayMode {
    Hidden,
    Recording,
    Processing,
    Done,
    Notice(String),
}

struct SharedOverlayState {
    mode: Mutex<OverlayMode>,
    position: AtomicU8,
    accent: Mutex<Accent>,
    style: Mutex<OverlayStyle>,
    target_hwnd: Mutex<isize>,
    expire_at: Mutex<Option<Instant>>,
    hwnd_raw: Mutex<isize>,
    levels: SharedLevels,
}

pub struct OverlayController {
    shared: Arc<SharedOverlayState>,
    thread_id: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
}

impl OverlayController {
    pub fn start(levels: SharedLevels, position: OverlayPosition) -> Result<Self, String> {
        let shared = Arc::new(SharedOverlayState {
            mode: Mutex::new(OverlayMode::Hidden),
            position: AtomicU8::new(if position == OverlayPosition::Top { 1 } else { 0 }),
            accent: Mutex::new(Accent::default()),
            style: Mutex::new(OverlayStyle::default()),
            target_hwnd: Mutex::new(0),
            expire_at: Mutex::new(None),
            hwnd_raw: Mutex::new(0),
            levels,
        });
        let thread_id = Arc::new(AtomicU32::new(0));
        let shared_w = Arc::clone(&shared);
        let tid_w = Arc::clone(&thread_id);
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<(), String>>(1);

        let handle = thread::Builder::new()
            .name("etrnl-overlay".into())
            .spawn(move || unsafe {
                tid_w.store(GetCurrentThreadId(), Ordering::Release);
                run_overlay_thread(shared_w, ready_tx);
            })
            .map_err(|e| format!("Failed spawning overlay thread: {e}"))?;

        ready_rx
            .recv()
            .map_err(|_| "Overlay thread exited before initialization".to_string())??;

        Ok(Self {
            shared,
            thread_id,
            handle: Some(handle),
        })
    }

    pub fn set_position(&self, position: OverlayPosition) {
        self.shared.position.store(
            if position == OverlayPosition::Top { 1 } else { 0 },
            Ordering::Relaxed,
        );
    }

    pub fn set_accent(&self, accent: Accent) {
        if let Ok(mut a) = self.shared.accent.lock() {
            *a = accent;
        }
    }

    pub fn set_style(&self, style: OverlayStyle) {
        if let Ok(mut s) = self.shared.style.lock() {
            *s = style;
        }
    }

    pub fn set_target_hwnd(&self, hwnd: isize) {
        if let Ok(mut g) = self.shared.target_hwnd.lock() {
            *g = hwnd;
        }
    }

    pub fn set_mode(&self, mode: OverlayMode) {
        if let Ok(mut g) = self.shared.mode.lock() {
            *g = mode.clone();
        }
        if let Ok(mut exp) = self.shared.expire_at.lock() {
            *exp = match mode {
                OverlayMode::Done => Some(Instant::now() + Duration::from_millis(800)),
                OverlayMode::Notice(_) => Some(Instant::now() + Duration::from_millis(1500)),
                _ => None,
            };
        }
        self.notify();
    }

    fn notify(&self) {
        if let Ok(raw) = self.shared.hwnd_raw.lock() {
            if *raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(*raw as *mut std::ffi::c_void)),
                        WM_OVERLAY_UPDATE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }
}

impl Drop for OverlayController {
    fn drop(&mut self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn windows_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut i32 as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() {
        enabled != 0
    } else {
        true
    }
}

fn load_font(embedded: &[u8]) -> Option<Font> {
    if let Ok(font) = Font::from_bytes(embedded, FontSettings::default()) {
        return Some(font);
    }
    ["C:\\Windows\\Fonts\\seguisb.ttf", "C:\\Windows\\Fonts\\arial.ttf"]
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .find_map(|bytes| Font::from_bytes(bytes, FontSettings::default()).ok())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub struct Renderer {
    font: Option<Font>,
    pub display_mode: OverlayMode,
    pub style: OverlayStyle,
    pub animations_enabled: bool,
    pub visibility: f32,
    pub target_visibility: f32,
    /// 0..=1: how far the overlay has unfolded from its middle.
    reveal: f32,
    pub accent: Accent,
    accent_time: AccentTime,
    backdrop: Backdrop,
    target_backdrop: Backdrop,
    motion: VoiceMotion,
    process_phase: f32,
    // Opacity of the three things the overlay can show; they cross-fade.
    voice_alpha: f32,
    processing_alpha: f32,
    label_alpha: f32,
    /// Text of the last label, and whether a check mark goes with it.
    label: (String, bool),
    recording_started: Option<Instant>,
    frozen_elapsed_secs: u64,
    last_tick: Instant,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            font: load_font(include_bytes!("../assets/onest-latin-600.ttf")),
            display_mode: OverlayMode::Hidden,
            style: OverlayStyle::default(),
            animations_enabled: true,
            visibility: 0.0,
            target_visibility: 0.0,
            reveal: 0.0,
            accent: Accent::default(),
            accent_time: AccentTime::default(),
            backdrop: Backdrop::default(),
            target_backdrop: Backdrop::default(),
            motion: VoiceMotion::default(),
            process_phase: 0.0,
            voice_alpha: 0.0,
            processing_alpha: 0.0,
            label_alpha: 0.0,
            label: (String::new(), false),
            recording_started: None,
            frozen_elapsed_secs: 0,
            last_tick: Instant::now(),
        }
    }

    /// Takes the backdrop at once; assign `target_backdrop` to blend into a new one.
    pub fn set_backdrop(&mut self, backdrop: Backdrop) {
        self.backdrop = backdrop;
        self.target_backdrop = backdrop;
    }

    pub fn set_target_mode(&mut self, next: OverlayMode) {
        if self.display_mode == next {
            return;
        }
        if next == OverlayMode::Recording {
            self.recording_started = Some(Instant::now());
            self.frozen_elapsed_secs = 0;
            self.motion = VoiceMotion::default();
        } else if next != OverlayMode::Hidden {
            if let Some(t0) = self.recording_started.take() {
                self.frozen_elapsed_secs = t0.elapsed().as_secs();
            }
        }
        match &next {
            OverlayMode::Processing => self.process_phase = 0.0,
            OverlayMode::Done => self.label = ("Inserted".to_string(), true),
            OverlayMode::Notice(text) => self.label = (text.clone(), false),
            _ => {}
        }
        self.display_mode = next;
        if self.visibility <= 0.01 {
            // Nothing on screen to fade from.
            self.reveal = 0.0;
            self.fade_layers(1.0);
        }
    }

    /// Moves each layer's opacity the share `k` of the way to where the mode wants it.
    fn fade_layers(&mut self, k: f32) {
        // While hiding, the last picture stays until it has faded as a whole.
        if self.display_mode == OverlayMode::Hidden {
            return;
        }
        let label = matches!(self.display_mode, OverlayMode::Done | OverlayMode::Notice(_));
        for (alpha, shown) in [
            (&mut self.voice_alpha, self.display_mode == OverlayMode::Recording),
            (&mut self.processing_alpha, self.display_mode == OverlayMode::Processing),
            (&mut self.label_alpha, label),
        ] {
            *alpha += (shown as u8 as f32 - *alpha) * k;
        }
    }

    pub fn render_frame(&mut self, width: u32, height: u32, scale: f32, levels: &SharedLevels) -> Pixmap {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;
        self.render_frame_dt(width, height, scale, levels, dt)
    }

    pub fn render_frame_dt(
        &mut self,
        width: u32,
        height: u32,
        scale: f32,
        levels: &SharedLevels,
        dt: f32,
    ) -> Pixmap {
        // Exponential ease-out both ways, so an interrupted show/hide never jumps.
        let animated = self.animations_enabled;
        let ease = |rate: f32| if animated { 1.0 - (-rate * dt).exp() } else { 1.0 };
        let approach = |v: &mut f32, target: f32, rate: f32| {
            *v += (target - *v) * ease(rate);
            if (target - *v).abs() < 0.004 {
                *v = target;
            }
        };
        approach(&mut self.visibility, self.target_visibility, 14.0);
        approach(&mut self.reveal, self.target_visibility, 7.0);
        self.fade_layers(ease(11.0));
        self.backdrop.approach(&self.target_backdrop, ease(8.0));

        self.process_phase = (self.process_phase + dt / 1.1) % 1.0;
        let recording = self.display_mode == OverlayMode::Recording;
        self.motion.advance(dt, recording.then(|| (levels.snapshot(), levels.rms())));
        // The colors move faster with the voice.
        self.accent.advance(&mut self.accent_time, dt, self.motion.glow);

        let mut frame = Pixmap::new(width, height).expect("valid overlay pixmap");
        if self.visibility <= 0.005 {
            return frame;
        }
        let cx = width as f32 * 0.5;
        let cy = height as f32 * 0.5;
        let mut stage = Stage {
            pixmap: &mut frame,
            cx,
            cy,
            scale,
            alpha: self.voice_alpha,
            accent: self.accent,
            time: self.accent_time,
            backdrop: &self.backdrop,
        };
        if self.voice_alpha > 0.01 {
            draw_voice(&mut stage, self.style, &self.motion);
        }
        if self.processing_alpha > 0.01 {
            stage.alpha = self.processing_alpha;
            draw_processing(&mut stage, self.process_phase);
        }
        let timer_alpha = (self.voice_alpha + self.processing_alpha).min(1.0);
        if timer_alpha > 0.01 {
            self.draw_timer(&mut frame, cx, cy, scale, timer_alpha);
        }
        if self.label_alpha > 0.01 {
            self.draw_label(&mut frame, cx, cy, scale);
        }
        if self.visibility < 1.0 || self.reveal < 1.0 {
            self.unfold(&mut frame, cx, scale);
        }
        frame
    }

    /// Letters and outline at a place on the canvas, `u` running 0-1 from left to right.
    fn inks(&self, u: f32) -> ([u8; 3], [u8; 3]) {
        text_inks(self.accent, u, self.accent_time, self.backdrop.light(u))
    }

    fn draw_timer(&self, pixmap: &mut Pixmap, cx: f32, cy: f32, scale: f32, alpha: f32) {
        let secs = self.recording_started.map_or(self.frozen_elapsed_secs, |t| t.elapsed().as_secs());
        if let Some(font) = &self.font {
            let text = format!("{}:{:02}", secs / 60, secs % 60);
            let left = cx + (FIELD_W * 0.5 + TIMER_GAP) * scale;
            let inks = self.inks(0.92);
            draw_outlined(pixmap, font, &text, TIMER_PX * scale, left, cy, inks, OUTLINE * scale, alpha);
        }
    }

    fn draw_label(&self, pixmap: &mut Pixmap, cx: f32, cy: f32, scale: f32) {
        let Some(font) = &self.font else { return };
        let (text, check) = &self.label;
        let px = LABEL_PX * scale;
        let icon = if *check { 25.0 * scale } else { 0.0 };
        let left = cx - (icon + measure_text_width(font, text, px)) * 0.5;
        let inks = self.inks(0.5);
        if *check {
            let at = |x: f32, y: f32| (left + x * scale, cy + (y - 9.0) * scale);
            let mut pb = PathBuilder::new();
            let ((x0, y0), (x1, y1), (x2, y2)) = (at(3.5, 9.5), at(7.5, 13.5), at(14.5, 5.0));
            pb.move_to(x0, y0);
            pb.line_to(x1, y1);
            pb.line_to(x2, y2);
            if let Some(path) = pb.finish() {
                for (rgb, width) in [(inks.1, 2.4 + OUTLINE * 2.0), (inks.0, 2.4)] {
                    let mut paint = Paint { anti_alias: true, ..Paint::default() };
                    paint.set_color(rgba(rgb, self.label_alpha));
                    pixmap.stroke_path(&path, &paint, &round_stroke(width * scale), Transform::identity(), None);
                }
            }
        }
        draw_outlined(pixmap, font, text, px, left + icon, cy, inks, OUTLINE * scale, self.label_alpha);
    }

    /// Fades the whole picture, and opens it from the middle behind a soft edge.
    fn unfold(&self, pixmap: &mut Pixmap, cx: f32, scale: f32) {
        const SOFT: f32 = 150.0;
        let half = (self.reveal * (CANVAS_LOGICAL_W * 0.5 + SOFT) * scale).max(1.0);
        let edge = (SOFT * scale / (2.0 * half)).min(0.5);
        let keep = |at: f32, share: f32| GradientStop::new(at, rgba([255; 3], share * self.visibility));
        let shader = LinearGradient::new(
            Point::from_xy(cx - half, 0.0),
            Point::from_xy(cx + half, 0.0),
            vec![
                keep(0.0, 0.0),
                keep(edge * 0.5, 0.5),
                keep(edge, 1.0),
                keep(1.0 - edge, 1.0),
                keep(1.0 - edge * 0.5, 0.5),
                keep(1.0, 0.0),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        );
        let whole = Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32);
        if let (Some(shader), Some(whole)) = (shader, whole) {
            let paint = Paint { shader, blend_mode: BlendMode::DestinationIn, ..Paint::default() };
            pixmap.fill_rect(whole, &paint, Transform::identity(), None);
        }
    }
}

/// The chosen colors. The pill is designed in blue; `tint` turns those blues to the hue at a place.
#[derive(Debug, Clone, Copy)]
pub struct Accent {
    pub hue: f32,
    pub hue2: f32,
    pub mode: AccentMode,
}

impl Default for Accent {
    fn default() -> Self {
        Self {
            hue: DEFAULT_ACCENT_HUE as f32,
            hue2: DEFAULT_ACCENT_HUE2 as f32,
            mode: AccentMode::Solid,
        }
    }
}

impl From<&UserSettings> for Accent {
    fn from(s: &UserSettings) -> Self {
        Self { hue: s.accent_hue as f32, hue2: s.accent_hue2 as f32, mode: s.accent_mode }
    }
}

/// How far the colors have moved: seconds, and one-way trips from one hue to the other.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AccentTime {
    secs: f32,
    trips: f32,
}

impl Accent {
    /// Same colors as `hueAt` in the window (ui/src/main.ts): `u` runs 0-1 from left to right.
    fn hue_at(self, u: f32, time: AccentTime) -> f32 {
        let pos = match self.mode {
            AccentMode::Solid => return self.hue,
            AccentMode::Gradient => u + 0.18 * (time.secs / 28.0 * TAU).sin(),
            AccentMode::Flow => u * 0.6 + time.trips,
        };
        let folded = (pos % 2.0).abs();
        let share = if folded > 1.0 { 2.0 - folded } else { folded };
        self.hue + (self.hue2 - self.hue) * share
    }

    pub(crate) fn tint(self, rgb: [u8; 3], u: f32, time: AccentTime) -> [u8; 3] {
        let degrees = self.hue_at(u, time) - DEFAULT_ACCENT_HUE as f32;
        if degrees == 0.0 { rgb } else { rotate_hue(rgb, degrees) }
    }

    /// One trip takes 5 s, or longer for a wide range; a voice hurries it.
    fn advance(self, time: &mut AccentTime, dt: f32, voice: f32) {
        let dt = dt * (1.0 + voice * 2.0);
        time.secs += dt;
        time.trips = (time.trips + dt / ((self.hue2 - self.hue).abs() / 30.0).max(5.0)) % 2.0;
    }
}

/// Turns the hue, keeping HSL saturation and lightness.
fn rotate_hue(rgb: [u8; 3], degrees: f32) -> [u8; 3] {
    let [r, g, b] = rgb.map(|c| c as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (light, chroma) = ((max + min) * 0.5, max - min);
    if chroma <= 0.0 {
        return rgb;
    }
    let sector = if max == r {
        (g - b) / chroma
    } else if max == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };
    let hue = (sector * 60.0 + degrees).rem_euclid(360.0);
    [0.0, 8.0, 4.0].map(|n: f32| {
        let k = (n + hue / 30.0) % 12.0;
        let c = light - chroma * 0.5 * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (c.clamp(0.0, 1.0) * 255.0).round() as u8
    })
}

pub(crate) fn rgba(rgb: [u8; 3], alpha: f32) -> Color {
    let [r, g, b] = rgb.map(|c| c as f32 / 255.0);
    Color::from_rgba(r, g, b, alpha.clamp(0.0, 1.0)).unwrap()
}

/// Baseline that centres capitals and digits on `cy`.
fn centered_baseline(font: &Font, px: f32, cy: f32) -> f32 {
    cy + font.metrics('0', px).bounds.height * 0.5
}

/// Digits all take the same room, so a running timer never shifts. A little extra keeps the
/// outlines of neighbouring letters apart.
fn advance_width(font: &Font, ch: char, px: f32) -> f32 {
    font.metrics(if ch.is_ascii_digit() { '0' } else { ch }, px).advance_width + px * 0.08
}

fn measure_text_width(font: &Font, text: &str, px: f32) -> f32 {
    text.chars().map(|ch| advance_width(font, ch, px)).sum()
}

/// Text with an even outline of `radius`, readable on any background.
#[allow(clippy::too_many_arguments)]
fn draw_outlined(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    px: f32,
    left: f32,
    cy: f32,
    (letters, outline): ([u8; 3], [u8; 3]),
    radius: f32,
    opacity: f32,
) {
    // The text goes into a coverage map first; the outline is that map grown by the radius.
    let pad = radius.ceil() as i32 + 2;
    let w = measure_text_width(font, text, px).ceil() as i32 + pad * 2 + 4;
    let h = (px * 1.6).ceil() as i32 + pad * 2;
    let (ox, oy) = (left.floor() as i32 - pad, (cy - h as f32 * 0.5).floor() as i32);
    let mut cover = vec![0.0_f32; (w * h) as usize];
    let baseline = centered_baseline(font, px, cy);
    let mut pen = left;
    for ch in text.chars() {
        let (m, bitmap) = font.rasterize(ch, px);
        let room = advance_width(font, ch, px);
        let gx = (pen + (room - m.advance_width) * 0.5 + m.xmin as f32).round() as i32 - ox;
        let gy = (baseline - m.height as f32 - m.ymin as f32).round() as i32 - oy;
        for (i, &c) in bitmap.iter().enumerate() {
            let (x, y) = (gx + (i % m.width) as i32, gy + (i / m.width) as i32);
            if (0..w).contains(&x) && (0..h).contains(&y) {
                let slot = &mut cover[(y * w + x) as usize];
                *slot = slot.max(c as f32 / 255.0);
            }
        }
        pen += room;
    }

    let reach = radius.ceil() as i32;
    let brush: Vec<(i32, i32, f32)> = (-reach..=reach)
        .flat_map(|dy| (-reach..=reach).map(move |dx| (dx, dy)))
        .map(|(dx, dy)| (dx, dy, (radius + 0.5 - ((dx * dx + dy * dy) as f32).sqrt()).clamp(0.0, 1.0)))
        .filter(|b| b.2 > 0.0)
        .collect();
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let data = pixmap.data_mut();
    for y in 0..h {
        for x in 0..w {
            let (px_x, px_y) = (x + ox, y + oy);
            if !(0..pw).contains(&px_x) || !(0..ph).contains(&px_y) {
                continue;
            }
            let grown = brush
                .iter()
                .filter(|(dx, dy, _)| (0..w).contains(&(x + dx)) && (0..h).contains(&(y + dy)))
                .map(|(dx, dy, k)| cover[((y + dy) * w + x + dx) as usize] * k)
                .fold(0.0_f32, f32::max);
            if grown <= 0.003 {
                continue;
            }
            let text_a = cover[(y * w + x) as usize];
            let i = ((px_y * pw + px_x) * 4) as usize;
            // Premultiplied: the letters over the outline, then both over what is there.
            let a = (text_a + grown * (1.0 - text_a)) * opacity;
            for k in 0..3 {
                let c = (letters[k] as f32 * text_a + outline[k] as f32 * grown * (1.0 - text_a)) * opacity;
                data[i + k] = (c + data[i + k] as f32 * (1.0 - a)).round().min(255.0) as u8;
            }
            data[i + 3] = (255.0 * a + data[i + 3] as f32 * (1.0 - a)).round().min(255.0) as u8;
        }
    }
}

unsafe fn monitor_placement(
    target_hwnd: HWND,
    position: OverlayPosition,
) -> Area {
    let monitor = unsafe { MonitorFromWindow(target_hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetMonitorInfoW(monitor, &mut mi) };

    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        let d = unsafe { GetDpiForWindow(target_hwnd) };
        if d > 0 {
            dpi_x = d;
        }
    }
    let scale = (dpi_x as f32 / 96.0).clamp(1.0, 3.0);
    let w = (CANVAS_LOGICAL_W * scale).round() as u32;
    let h = (CANVAS_LOGICAL_H * scale).round() as u32;

    let work = mi.rcWork;
    let x = work.left + ((work.right - work.left) - w as i32) / 2;
    let middle = (h / 2) as i32;
    let gap = (EDGE_GAP * scale).round() as i32;
    let y = match position {
        OverlayPosition::Bottom => work.bottom - gap - middle,
        OverlayPosition::Top => work.top + gap - middle,
    };
    Area { x, y, w: w as i32, h: h as i32, scale }
}

unsafe fn push_layered_bitmap(hwnd: HWND, pixmap: &Pixmap, x: i32, y: i32) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mem_dc = unsafe { CreateCompatibleDC(None) };
    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(dib): Result<HBITMAP, _> =
        (unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) })
    else {
        let _ = unsafe { DeleteDC(mem_dc) };
        return;
    };

    if !bits_ptr.is_null() {
        let src = pixmap.data();
        let dst = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len()) };
        // Convert premultiplied RGBA (tiny-skia) to premultiplied BGRA (Win32 ULW).
        for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }

    let old_obj: HGDIOBJ = unsafe { SelectObject(mem_dc, dib.into()) };
    let pt_dst = POINT { x, y };
    let pt_src = POINT { x: 0, y: 0 };
    let size = SIZE { cx: w, cy: h };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    unsafe {
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&size),
            Some(mem_dc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
    }
}

/// Waits for the desktop compositor, so every frame stays on screen equally long. WM_TIMER only
/// fires on a ~15.6 ms grid that drifts against the display and makes even motion stutter.
/// `last` is when the previous wait ended; time spent drawing since then counts towards the frame.
fn wait_for_next_frame(last: &mut Instant) {
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    let hz = match unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) } {
        Ok(()) if info.rateRefresh.uiDenominator > 0 => {
            info.rateRefresh.uiNumerator as f32 / info.rateRefresh.uiDenominator as f32
        }
        _ => 60.0,
    };
    // Half a refresh of slack: the wake-ups themselves are not perfectly even.
    let due = Duration::from_secs_f32((refreshes_per_frame(hz) as f32 - 0.5) / hz.max(1.0));
    loop {
        if unsafe { DwmFlush() }.is_err() {
            thread::sleep(Duration::from_millis(16));
            break;
        }
        if last.elapsed() >= due {
            break;
        }
    }
    *last = Instant::now();
}

fn refreshes_per_frame(hz: f32) -> u32 {
    (hz / TARGET_FPS).round().clamp(1.0, 8.0) as u32
}

unsafe fn run_overlay_thread(
    shared: Arc<SharedOverlayState>,
    ready_tx: crossbeam_channel::Sender<Result<(), String>>,
) {
    let class_name = wide_null("etrnlVoiceOverlayClass");
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {e}")));
            return;
        }
    };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    let ex_style = WS_EX_LAYERED
        | WS_EX_TOPMOST
        | WS_EX_TOOLWINDOW
        | WS_EX_NOACTIVATE
        | WS_EX_TRANSPARENT;

    let hwnd = match unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(wide_null("etrnlVoice Overlay").as_ptr()),
            WS_POPUP,
            0,
            0,
            CANVAS_LOGICAL_W as i32,
            CANVAS_LOGICAL_H as i32,
            None,
            None,
            Some(hinst.into()),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {e}")));
            return;
        }
    };

    if let Ok(mut raw) = shared.hwnd_raw.lock() {
        *raw = hwnd.0 as isize;
    }
    let _ = ready_tx.send(Ok(()));

    let mut renderer = Renderer::new();
    let mut animating = false;
    let mut last_frame = Instant::now();
    let mut area = Area { x: 0, y: 0, w: CANVAS_LOGICAL_W as i32, h: CANVAS_LOGICAL_H as i32, scale: 1.0 };
    let mut watcher = BackdropWatcher::new();
    let mut looked_at = Instant::now();

    let mut msg = MSG::default();
    'run: loop {
        // Sleep until there is something to show, then keep drawing until it is hidden again.
        let mut draw = animating;
        if animating {
            wait_for_next_frame(&mut last_frame);
        } else {
            if !unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                break;
            }
            draw |= msg.message == WM_OVERLAY_UPDATE;
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                break 'run;
            }
            draw |= msg.message == WM_OVERLAY_UPDATE;
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if draw {
            // Auto-expire Done (800ms) and Notice (1500ms).
            let expired = shared
                .expire_at
                .lock()
                .ok()
                .and_then(|exp| *exp)
                .map(|until| Instant::now() >= until)
                .unwrap_or(false);
            if expired {
                if let Ok(mut m) = shared.mode.lock() {
                    if matches!(*m, OverlayMode::Done | OverlayMode::Notice(_)) {
                        *m = OverlayMode::Hidden;
                    }
                }
                if let Ok(mut exp) = shared.expire_at.lock() {
                    *exp = None;
                }
            }

            let desired = shared
                .mode
                .lock()
                .map(|m| m.clone())
                .unwrap_or(OverlayMode::Hidden);

            if desired == OverlayMode::Hidden {
                renderer.target_visibility = 0.0;
            } else {
                let pos = if shared.position.load(Ordering::Relaxed) == 1 {
                    OverlayPosition::Top
                } else {
                    OverlayPosition::Bottom
                };
                renderer.accent = shared.accent.lock().map(|a| *a).unwrap_or_default();
                renderer.style = shared.style.lock().map(|s| *s).unwrap_or_default();

                if renderer.visibility <= 0.01 {
                    renderer.animations_enabled = windows_animations_enabled();
                    let target_raw = shared.target_hwnd.lock().map(|g| *g).unwrap_or(0);
                    let target_hwnd = HWND(target_raw as *mut std::ffi::c_void);
                    area = unsafe { monitor_placement(target_hwnd, pos) };
                    renderer.set_backdrop(watcher.begin(area));
                    looked_at = Instant::now();
                    unsafe {
                        let _ = ShowWindowNoActivate(hwnd);
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            area.x,
                            area.y,
                            area.w,
                            area.h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOSIZE,
                        );
                    }
                } else if looked_at.elapsed() >= BACKDROP_EVERY {
                    watcher.request(area);
                    looked_at = Instant::now();
                }
                if let Some(backdrop) = watcher.latest() {
                    renderer.target_backdrop = backdrop;
                }
                renderer.set_target_mode(desired);
                renderer.target_visibility = 1.0;
            }

            let pixmap = renderer.render_frame(area.w as u32, area.h as u32, area.scale, &shared.levels);
            unsafe {
                push_layered_bitmap(hwnd, &pixmap, area.x, area.y);
            }

            animating = renderer.target_visibility > 0.0 || renderer.visibility > 0.005;
            if !animating {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd, SW_HIDE);
                }
                renderer.set_target_mode(OverlayMode::Hidden);
            }
        }
    }

    if let Ok(mut raw) = shared.hwnd_raw.lock() {
        *raw = 0;
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

#[allow(non_snake_case)]
unsafe fn ShowWindowNoActivate(hwnd: HWND) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd, SW_SHOWNOACTIVATE).as_bool() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn border_max_alpha(pm: &Pixmap) -> u8 {
        let w = pm.width();
        let h = pm.height();
        let data = pm.data();
        let mut max_a = 0u8;
        for x in 0..w {
            max_a = max_a.max(data[(x * 4 + 3) as usize]);
            max_a = max_a.max(data[(((h - 1) * w + x) * 4 + 3) as usize]);
        }
        for y in 0..h {
            max_a = max_a.max(data[(y * w * 4 + 3) as usize]);
            max_a = max_a.max(data[((y * w + (w - 1)) * 4 + 3) as usize]);
        }
        max_a
    }

    const STYLES: [OverlayStyle; 5] = [
        OverlayStyle::Wave,
        OverlayStyle::Tape,
        OverlayStyle::Silhouette,
        OverlayStyle::Bars,
        OverlayStyle::Beam,
    ];

    fn count_visible(pm: &Pixmap) -> usize {
        pm.data().chunks_exact(4).filter(|p| p[3] > 20).count()
    }

    #[test]
    fn renders_all_states_without_clipping_at_100_and_150_dpi() {
        let levels = SharedLevels::new();
        levels.set(&[0.9; crate::audio::LEVEL_BANDS], 1.0);

        for scale in [1.0_f32, 1.5_f32] {
            let w = (CANVAS_LOGICAL_W * scale).round() as u32;
            let h = (CANVAS_LOGICAL_H * scale).round() as u32;
            for style in STYLES {
                let mut r = Renderer::new();
                r.style = style;
                r.animations_enabled = false;
                r.target_visibility = 1.0;

                for mode in [
                    OverlayMode::Recording,
                    OverlayMode::Processing,
                    OverlayMode::Done,
                    OverlayMode::Notice("Copied (admin window)".to_string()),
                ] {
                    r.set_target_mode(mode.clone());
                    let mut pm = r.render_frame_dt(w, h, scale, &levels, 0.05);
                    let more = if mode == OverlayMode::Recording { 12 } else { 0 };
                    for _ in 0..more {
                        pm = r.render_frame_dt(w, h, scale, &levels, 0.05);
                    }
                    let what = format!("{style:?} {mode:?} at scale {scale}");
                    assert!(count_visible(&pm) > 500, "{what} rendered empty");
                    assert!(border_max_alpha(&pm) < 12, "{what} clipped at {}", border_max_alpha(&pm));
                }
            }
        }
    }

    #[test]
    fn nothing_but_the_drawing_covers_the_screen() {
        let mut r = Renderer::new();
        r.animations_enabled = false;
        r.target_visibility = 1.0;
        r.set_target_mode(OverlayMode::Recording);
        let (w, h) = (CANVAS_LOGICAL_W as u32, CANVAS_LOGICAL_H as u32);
        let pm = r.render_frame_dt(w, h, 1.0, &SharedLevels::new(), 0.016);
        // In silence there is a line and a timer, and no pill around them.
        let alpha = |x: u32, y: u32| pm.pixel(x, y).unwrap().alpha();
        assert!(alpha(w / 2, h / 2) > 200);
        assert_eq!((alpha(w / 2, h / 2 - 12), alpha(w / 2, h / 2 + 12)), (0, 0));
    }

    /// Mean lightness of the opaque pixels on the middle line.
    fn line_lightness(backdrop: Backdrop) -> f32 {
        let mut r = Renderer::new();
        r.animations_enabled = false;
        r.target_visibility = 1.0;
        r.set_backdrop(backdrop);
        r.set_target_mode(OverlayMode::Recording);
        let (w, h) = (CANVAS_LOGICAL_W as u32, CANVAS_LOGICAL_H as u32);
        let pm = r.render_frame_dt(w, h, 1.0, &SharedLevels::new(), 0.016);
        let p = pm.pixel(w / 2, h / 2).unwrap().demultiply();
        (p.red() as f32 + p.green() as f32 + p.blue() as f32) / 765.0
    }

    #[test]
    fn colours_suit_the_background() {
        let (on_dark, on_light) = (line_lightness(Backdrop::even(0.1)), line_lightness(Backdrop::even(1.0)));
        assert!(on_dark > 0.65 && on_light < 0.55, "on dark {on_dark}, on light {on_light}");
    }

    #[test]
    fn frames_land_on_whole_refreshes() {
        let got = [60.0, 75.0, 120.0, 144.0, 180.0, 240.0].map(refreshes_per_frame);
        assert_eq!(got, [1, 1, 2, 2, 2, 3]);
    }

    #[test]
    fn accent_turns_blue_into_the_chosen_hue() {
        let blue = [0x2F, 0x5B, 0xFF];
        let start = AccentTime::default();
        assert_eq!(Accent::default().tint(blue, 1.0, start), blue);
        let red = Accent { hue: 0.0, ..Accent::default() }.tint(blue, 0.0, start);
        assert!(red[0] == 255 && red[1] < 60 && red[2] < 60, "{red:?}");
        let turned = Accent { hue2: 287.0, mode: AccentMode::Gradient, ..Accent::default() }.tint(blue, 1.0, start);
        assert!(turned[0] > 180 && turned[2] == 255, "{turned:?}");
    }

    #[test]
    fn flow_travels_between_the_two_hues_and_back() {
        let flow = Accent { hue: 200.0, hue2: 300.0, mode: AccentMode::Flow };
        let mut time = AccentTime::default();
        let mut seen = Vec::new();
        for _ in 0..(12.0 / 0.016) as usize {
            flow.advance(&mut time, 0.016, 0.0);
            seen.push(flow.hue_at(0.0, time));
        }
        let (low, high) = seen.iter().fold((f32::MAX, f32::MIN), |(l, h), &x| (l.min(x), h.max(x)));
        assert!((200.0..205.0).contains(&low) && high > 295.0 && high <= 300.0, "{low}..{high}");
        // No jumps, not even where the way back begins.
        assert!(seen.windows(2).all(|w| (w[0] - w[1]).abs() < 1.0));
    }

    #[test]
    fn done_interrupts_cleanly_for_new_recording() {
        let mut r = Renderer::new();
        r.visibility = 1.0;
        r.target_visibility = 1.0;
        r.set_target_mode(OverlayMode::Done);
        assert_eq!(r.display_mode, OverlayMode::Done);
        r.set_target_mode(OverlayMode::Recording);
        assert_eq!(r.display_mode, OverlayMode::Recording);
    }
}
