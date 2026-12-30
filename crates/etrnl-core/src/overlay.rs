use std::f32::consts::TAU;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fontdue::{Font, FontSettings};
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, PathBuilder,
    Pixmap, PixmapPaint, Point, RadialGradient, SpreadMode, Stroke, Transform,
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

use crate::audio::{LEVEL_BANDS, SharedLevels};
use crate::state::{
    AccentMode, DEFAULT_ACCENT_HUE, DEFAULT_ACCENT_HUE2, OverlayPosition, UserSettings,
};

const WM_OVERLAY_UPDATE: u32 = WM_APP + 17;
/// Screens faster than this get a frame every second (third, ...) refresh.
const TARGET_FPS: f32 = 75.0;

// The "2. Струна" pill design, flattened: long and low. Logical px; the canvas leaves room for the shadow.
pub const CANVAS_LOGICAL_W: f32 = 660.0;
pub const CANVAS_LOGICAL_H: f32 = 132.0;
const PILL_FULL_W: f32 = 560.0;
const PILL_DONE_W: f32 = 140.0;
const PILL_H: f32 = 32.0;
const PILL_EDGE_GAP: f32 = 34.0;
const STRING_LEFT: f32 = 14.0;
const STRING_W: f32 = 484.0;
/// The strings bend towards this offset from the middle but never reach the pill edge.
const STRING_REACH: f32 = 13.0;
const TIMER_RIGHT: f32 = 16.0;
const TIMER_PX: f32 = 12.0;
const LABEL_PX: f32 = 12.5;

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

/// Cached static pill shell (shadow + body gradient + border + top highlight) and interior clip mask.
struct CachedPillBody {
    canvas_w: u32,
    canvas_h: u32,
    pill_w_key: u32, // quantized in half logical pixels
    body_pixmap: Pixmap,
    clip_mask: Mask,
}

/// Fast 1D normalized Gaussian kernel with given sigma (in pixels).
fn gaussian_kernel(sigma: f32) -> Vec<f32> {
    let radius = (sigma * 3.0).ceil() as usize;
    let mut k = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0_f32;
    let inv2s2 = 1.0 / (2.0 * sigma * sigma);
    for i in -(radius as isize)..=(radius as isize) {
        let v = (-(i as f32 * i as f32) * inv2s2).exp();
        k.push(v);
        sum += v;
    }
    for v in &mut k {
        *v /= sum;
    }
    k
}

/// Separable Gaussian blur on a single-channel f32 alpha buffer (`w x h`).
fn blur_alpha(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let k = gaussian_kernel(sigma);
    let r = k.len() / 2;
    let mut tmp = vec![0.0_f32; w * h];
    let mut dst = vec![0.0_f32; w * h];

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0_f32;
            for (ki, &kv) in k.iter().enumerate() {
                let sx = x as isize + ki as isize - r as isize;
                if sx >= 0 && sx < w as isize {
                    acc += src[row + sx as usize] * kv;
                }
            }
            tmp[row + x] = acc;
        }
    }

    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0_f32;
            for (ki, &kv) in k.iter().enumerate() {
                let sy = y as isize + ki as isize - r as isize;
                if sy >= 0 && sy < h as isize {
                    acc += tmp[sy as usize * w + x] * kv;
                }
            }
            dst[y * w + x] = acc;
        }
    }
    dst
}

impl CachedPillBody {
    fn build(canvas_w: u32, canvas_h: u32, pill_w_logical: f32, scale: f32) -> Self {
        let mut body = Pixmap::new(canvas_w, canvas_h).expect("valid cached pill pixmap");
        let cx = canvas_w as f32 * 0.5;
        let cy = canvas_h as f32 * 0.5;
        let pill_w = pill_w_logical * scale;
        let pill_h = PILL_H * scale;
        let x0 = cx - pill_w * 0.5;
        let y0 = cy - pill_h * 0.5;
        let radius = pill_h * 0.5;

        // Smooth Gaussian drop shadow (rendered at half res once per cached pill width, zero banding).
        let sw = (canvas_w / 2).max(1);
        let sh = (canvas_h / 2).max(1);
        let sx = sw as f32 / canvas_w as f32;
        let sy = sh as f32 / canvas_h as f32;
        // CSS: 0 8px 24px rgba(0,0,0,.36), 0 2px 6px rgba(0,0,0,.30); sigma = blur / 2.
        let shadow_layer = |dy: f32, blur: f32| -> Vec<f32> {
            let mut mask = Mask::new(sw, sh).expect("valid shadow mask");
            if let Some(sp) = build_rounded_rect(
                x0 * sx,
                (y0 + dy * scale) * sy,
                pill_w * sx,
                pill_h * sy,
                radius * sy,
            ) {
                mask.fill_path(&sp, FillRule::Winding, true, Transform::identity());
            }
            let alpha: Vec<f32> = mask.data().iter().map(|&b| b as f32 / 255.0).collect();
            blur_alpha(&alpha, sw as usize, sh as usize, blur * 0.5 * scale * sy)
        };
        let blurred_wide = shadow_layer(8.0, 24.0);
        let blurred_tight = shadow_layer(2.0, 6.0);
        let cw = canvas_w as usize;
        let ch = canvas_h as usize;
        let sw_u = sw as usize;
        let sh_u = sh as usize;
        let bdata = body.data_mut();
        for y in 0..ch {
            let fy = (y as f32 * sy).min((sh_u - 1) as f32);
            let y0i = fy.floor() as usize;
            let y1i = (y0i + 1).min(sh_u - 1);
            let wy = fy - y0i as f32;
            for x in 0..cw {
                let fx = (x as f32 * sx).min((sw_u - 1) as f32);
                let x0i = fx.floor() as usize;
                let x1i = (x0i + 1).min(sw_u - 1);
                let wx = fx - x0i as f32;
                let w_val = (blurred_wide[y0i * sw_u + x0i] * (1.0 - wx)
                    + blurred_wide[y0i * sw_u + x1i] * wx)
                    * (1.0 - wy)
                    + (blurred_wide[y1i * sw_u + x0i] * (1.0 - wx)
                        + blurred_wide[y1i * sw_u + x1i] * wx)
                        * wy;
                let t_val = (blurred_tight[y0i * sw_u + x0i] * (1.0 - wx)
                    + blurred_tight[y0i * sw_u + x1i] * wx)
                    * (1.0 - wy)
                    + (blurred_tight[y1i * sw_u + x0i] * (1.0 - wx)
                        + blurred_tight[y1i * sw_u + x1i] * wx)
                        * wy;
                let a = 1.0 - (1.0 - w_val * 0.36) * (1.0 - t_val * 0.30);
                if a > 0.002 {
                    let i = (y * cw + x) * 4;
                    bdata[i + 3] = (a * 255.0).round() as u8;
                }
            }
        }

        // Main dark capsule body: vertical gradient #171717 -> #0B0B0B.
        if let Some(path) = build_rounded_rect(x0, y0, pill_w, pill_h, radius) {
            let mut paint = Paint::default();
            paint.anti_alias = true;
            paint.shader = LinearGradient::new(
                Point::from_xy(0.0, y0),
                Point::from_xy(0.0, y0 + pill_h),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(0x17, 0x17, 0x17, 0xFF)),
                    GradientStop::new(1.0, Color::from_rgba8(0x0B, 0x0B, 0x0B, 0xFF)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            )
            .unwrap();
            body.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }

        // Interior clip mask matching the pill body exactly.
        let mut clip_mask = Mask::new(canvas_w, canvas_h).expect("valid clip mask");
        if let Some(path) = build_rounded_rect(x0, y0, pill_w, pill_h, radius) {
            clip_mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }

        // 1px border rgba(255,255,255,0.10) with slightly brighter top edge highlight.
        if let Some(border_path) = build_rounded_rect(
            x0 + 0.5 * scale,
            y0 + 0.5 * scale,
            pill_w - scale,
            pill_h - scale,
            (radius - 0.5 * scale).max(0.0),
        ) {
            let mut bp = Paint::default();
            bp.anti_alias = true;
            bp.shader = LinearGradient::new(
                Point::from_xy(0.0, y0),
                Point::from_xy(0.0, y0 + pill_h),
                vec![
                    GradientStop::new(0.0, Color::from_rgba(1.0, 1.0, 1.0, 0.19).unwrap()),
                    GradientStop::new(0.06, Color::from_rgba(1.0, 1.0, 1.0, 0.10).unwrap()),
                    GradientStop::new(1.0, Color::from_rgba(1.0, 1.0, 1.0, 0.10).unwrap()),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            )
            .unwrap();
            let stroke = Stroke {
                width: 1.0 * scale,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            body.stroke_path(
                &border_path,
                &bp,
                &stroke,
                Transform::identity(),
                Some(&clip_mask),
            );
        }

        // Content stays inside the border, so the glow never paints over its bottom line.
        let mut content_mask = Mask::new(canvas_w, canvas_h).expect("valid clip mask");
        if let Some(path) = build_rounded_rect(
            x0 + scale,
            y0 + scale,
            pill_w - 2.0 * scale,
            pill_h - 2.0 * scale,
            radius - scale,
        ) {
            content_mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }

        Self {
            canvas_w,
            canvas_h,
            pill_w_key: (pill_w_logical * 2.0).round() as u32,
            body_pixmap: body,
            clip_mask: content_mask,
        }
    }
}

pub struct Renderer {
    font_medium: Option<Font>,   // timer
    font_semibold: Option<Font>, // labels
    pub display_mode: OverlayMode,
    pub position: OverlayPosition,
    pub animations_enabled: bool,
    pub visibility: f32,
    pub target_visibility: f32,
    accent: Accent,
    accent_time: AccentTime,
    current_width: f32,
    width_from: f32,
    width_to: f32,
    width_anim_t: f32,
    process_phase: f32,
    motion: VoiceMotion,
    /// 1 while the voice strings are shown, fading to 0 as the processing string takes over.
    strings_alpha: f32,
    recording_started: Option<Instant>,
    frozen_elapsed_secs: u64,
    last_tick: Instant,
    body_cache: Option<CachedPillBody>,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            font_medium: load_font(include_bytes!("../assets/onest-latin-500.ttf")),
            font_semibold: load_font(include_bytes!("../assets/onest-latin-600.ttf")),
            display_mode: OverlayMode::Hidden,
            position: OverlayPosition::Bottom,
            animations_enabled: true,
            visibility: 0.0,
            target_visibility: 0.0,
            accent: Accent::default(),
            accent_time: AccentTime::default(),
            current_width: PILL_FULL_W,
            width_from: PILL_FULL_W,
            width_to: PILL_FULL_W,
            width_anim_t: 1.0,
            process_phase: 0.0,
            motion: VoiceMotion::default(),
            strings_alpha: 0.0,
            recording_started: None,
            frozen_elapsed_secs: 0,
            last_tick: Instant::now(),
            body_cache: None,
        }
    }

    pub fn desired_pill_width(&self, mode: &OverlayMode) -> f32 {
        match mode {
            OverlayMode::Recording | OverlayMode::Processing | OverlayMode::Hidden => PILL_FULL_W,
            OverlayMode::Done => PILL_DONE_W,
            OverlayMode::Notice(text) => {
                let measured = self
                    .font_semibold
                    .as_ref()
                    .map(|f| measure_text_width(f, text, LABEL_PX))
                    .unwrap_or_else(|| text.chars().count() as f32 * 7.2);
                (measured + 52.0).clamp(150.0, 380.0)
            }
        }
    }

    pub fn set_target_mode(&mut self, next: OverlayMode) {
        let prev = self.display_mode.clone();
        if prev != next {
            match &next {
                OverlayMode::Recording => {
                    self.recording_started = Some(Instant::now());
                    self.frozen_elapsed_secs = 0;
                    self.motion = VoiceMotion::default();
                    self.strings_alpha = 1.0;
                }
                OverlayMode::Processing => {
                    if let Some(t0) = self.recording_started.take() {
                        self.frozen_elapsed_secs = t0.elapsed().as_secs();
                    }
                    self.process_phase = 0.0;
                }
                OverlayMode::Done | OverlayMode::Notice(_) => {
                    if let Some(t0) = self.recording_started.take() {
                        self.frozen_elapsed_secs = t0.elapsed().as_secs();
                    }
                }
                OverlayMode::Hidden => {}
            }

            let target_w = self.desired_pill_width(&next);
            if self.visibility <= 0.01 || !self.animations_enabled {
                self.current_width = target_w;
                self.width_from = target_w;
                self.width_to = target_w;
                self.width_anim_t = 1.0;
            } else if (target_w - self.width_to).abs() > 0.5 {
                self.width_from = self.current_width;
                self.width_to = target_w;
                self.width_anim_t = 0.0;
            }

            self.display_mode = next;
        }
    }

    pub fn render_frame(
        &mut self,
        width: u32,
        height: u32,
        scale: f32,
        levels: &SharedLevels,
    ) -> Pixmap {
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
        if self.animations_enabled {
            self.visibility += (self.target_visibility - self.visibility) * (1.0 - (-14.0 * dt).exp());
        }
        if !self.animations_enabled || (self.target_visibility - self.visibility).abs() < 0.004 {
            self.visibility = self.target_visibility;
        }

        // Width ease-out animation (~320ms)
        if self.width_anim_t < 1.0 {
            if !self.animations_enabled {
                self.width_anim_t = 1.0;
                self.current_width = self.width_to;
            } else {
                self.width_anim_t = (self.width_anim_t + dt / 0.32).min(1.0);
                let e = ease_out_quart(self.width_anim_t);
                self.current_width = self.width_from + (self.width_to - self.width_from) * e;
            }
        }

        self.process_phase = (self.process_phase + dt / 1.1) % 1.0;

        let recording = self.display_mode == OverlayMode::Recording;
        self.motion.advance(dt, recording.then(|| (levels.snapshot(), levels.rms())));
        if !recording {
            self.strings_alpha *= (-9.0 * dt).exp();
        }

        let eased = self.visibility;

        let mut frame = Pixmap::new(width, height).expect("valid overlay pixmap");
        if eased <= 0.005 {
            return frame;
        }

        let pill_w_logical = self.current_width;
        let pill_w_key = (pill_w_logical * 2.0).round() as u32;
        let needs_rebuild = match &self.body_cache {
            Some(c) => c.canvas_w != width || c.canvas_h != height || c.pill_w_key != pill_w_key,
            None => true,
        };
        if needs_rebuild {
            self.body_cache = Some(CachedPillBody::build(width, height, pill_w_logical, scale));
        }

        let cached = self.body_cache.as_ref().unwrap();
        let mut content = cached.body_pixmap.clone();
        let cx = width as f32 * 0.5;
        let cy = height as f32 * 0.5;
        let pill_w = pill_w_logical * scale;
        let pill_h = PILL_H * scale;
        let x0 = cx - pill_w * 0.5;
        let y0 = cy - pill_h * 0.5;

        // The light follows the voice a beat behind the strings, so it swells instead of flickering.
        let glow = self.motion.glow;
        let accent = self.accent;
        accent.advance(&mut self.accent_time, dt, glow);
        let time = self.accent_time;
        draw_bottom_glow(&mut content, cx, y0 + pill_h, pill_w, scale, glow, accent, time, &cached.clip_mask);

        let string_x = x0 + STRING_LEFT * scale;
        let timer_x = x0 + pill_w - TIMER_RIGHT * scale;
        match self.display_mode.clone() {
            OverlayMode::Recording => {
                draw_strings(
                    &mut content,
                    string_x,
                    cy,
                    scale,
                    &self.motion,
                    self.strings_alpha,
                    accent,
                    time,
                    &cached.clip_mask,
                );
                let secs = self
                    .recording_started
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(self.frozen_elapsed_secs);
                self.draw_timer(&mut content, secs, timer_x, cy, scale);
            }
            OverlayMode::Processing => {
                // The strings settle while the processing string fades in over them.
                if self.strings_alpha > 0.01 {
                    draw_strings(
                        &mut content,
                        string_x,
                        cy,
                        scale,
                        &self.motion,
                        self.strings_alpha,
                        accent,
                        time,
                        &cached.clip_mask,
                    );
                }
                draw_processing_string(
                    &mut content,
                    string_x,
                    cy,
                    scale,
                    self.process_phase,
                    1.0 - self.strings_alpha,
                    accent,
                    time,
                    &cached.clip_mask,
                );
                self.draw_timer(&mut content, self.frozen_elapsed_secs, timer_x, cy, scale);
            }
            OverlayMode::Done => {
                let label = "Inserted";
                let text_w = self
                    .font_semibold
                    .as_ref()
                    .map(|f| measure_text_width(f, label, LABEL_PX * scale))
                    .unwrap_or(56.0 * scale);
                let icon = 18.0 * scale;
                let gap = 8.0 * scale;
                let start_x = cx - (icon + gap + text_w) * 0.5;
                let icon_y = cy - icon * 0.5;

                let mut cpb = PathBuilder::new();
                cpb.move_to(start_x + 3.5 * scale, icon_y + 9.5 * scale);
                cpb.line_to(start_x + 7.5 * scale, icon_y + 13.5 * scale);
                cpb.line_to(start_x + 14.5 * scale, icon_y + 5.0 * scale);
                if let Some(cp) = cpb.finish() {
                    let mut cp_paint = Paint::default();
                    cp_paint.anti_alias = true;
                    cp_paint.set_color(rgba(accent.tint([0x8F, 0xA9, 0xFF], 0.5, time), 1.0));
                    content.stroke_path(
                        &cp,
                        &cp_paint,
                        &round_stroke(2.2 * scale),
                        Transform::identity(),
                        Some(&cached.clip_mask),
                    );
                }

                if let Some(ref font) = self.font_semibold {
                    draw_text_left(
                        &mut content,
                        font,
                        label,
                        LABEL_PX * scale,
                        start_x + icon + gap,
                        cy,
                        [0xF4, 0xF4, 0xF4],
                        1.0,
                    );
                }
            }
            OverlayMode::Notice(text) => {
                if let Some(ref font) = self.font_semibold {
                    draw_centered_text(
                        &mut content,
                        font,
                        &text,
                        LABEL_PX * scale,
                        cx,
                        cy,
                        [0xF4, 0xF4, 0xF4],
                        1.0,
                    );
                }
            }
            OverlayMode::Hidden => {}
        }

        // Hidden state of the design: translateY(10px) scale(.94), mirrored for the top position.
        if eased >= 0.999 {
            return content;
        }
        let hidden = if self.animations_enabled { 1.0 - eased } else { 0.0 };
        let dir = if self.position == OverlayPosition::Top { -1.0 } else { 1.0 };
        let zoom = 1.0 - 0.06 * hidden;
        let paint = PixmapPaint {
            opacity: eased,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        let xf = Transform::from_translate(cx, cy + 10.0 * scale * hidden * dir)
            .pre_scale(zoom, zoom)
            .pre_translate(-cx, -cy);
        frame.draw_pixmap(0, 0, content.as_ref(), &paint, xf, None);
        frame
    }

    fn draw_timer(&self, pixmap: &mut Pixmap, secs: u64, right_x: f32, cy: f32, scale: f32) {
        if let Some(ref font) = self.font_medium {
            draw_timer_right(
                pixmap,
                font,
                &format!("{}:{:02}", secs / 60, secs % 60),
                TIMER_PX * scale,
                right_x,
                cy,
                [0xA8, 0xA8, 0xA8],
                1.0,
            );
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
struct AccentTime {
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

    fn tint(self, rgb: [u8; 3], u: f32, time: AccentTime) -> [u8; 3] {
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

fn round_stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn rgba(rgb: [u8; 3], alpha: f32) -> Color {
    let [r, g, b] = rgb.map(|c| c as f32 / 255.0);
    Color::from_rgba(r, g, b, alpha.clamp(0.0, 1.0)).unwrap()
}

/// Blue ellipse resting on the bottom edge: 80% of the pill wide, 48px tall, driven by low bands.
fn draw_bottom_glow(
    pixmap: &mut Pixmap,
    cx: f32,
    pill_bottom: f32,
    pill_w: f32,
    scale: f32,
    low: f32,
    accent: Accent,
    time: AccentTime,
    mask: &Mask,
) {
    const BLUE: [u8; 3] = [47, 91, 255];
    let opacity = (0.12 + low * 1.3).min(1.0);
    let rx = pill_w * 0.4 * (0.6 + low * 0.8);
    let ry = 24.0 * scale;
    let glow_cy = pill_bottom - 3.5 * scale;
    // One ellipse, or three side by side when the colour changes along the pill.
    let blobs: &[(f32, f32, f32)] = match accent.mode {
        AccentMode::Solid => &[(0.5, 1.0, 1.0)],
        _ => &[(0.2, 0.7, 0.7), (0.8, 0.7, 0.7), (0.5, 0.7, 0.7)],
    };
    for &(u, width, strength) in blobs {
        let (x, rx) = (cx + (u - 0.5) * pill_w, rx * width);
        let rgb = accent.tint(BLUE, u, time);
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.shader = RadialGradient::new(
            Point::from_xy(0.0, 0.0),
            0.0,
            Point::from_xy(0.0, 0.0),
            rx,
            vec![
                GradientStop::new(0.0, rgba(rgb, 0.85 * strength * opacity)),
                GradientStop::new(1.0, rgba(rgb, 0.0)),
            ],
            SpreadMode::Pad,
            Transform::from_translate(x, glow_cy).pre_scale(1.0, ry / rx),
        )
        .unwrap();
        if let Some(rect) = tiny_skia::Rect::from_xywh(x - rx, glow_cy - ry, rx * 2.0, ry * 2.0) {
            pixmap.fill_rect(rect, &paint, Transform::identity(), Some(mask));
        }
    }
}

/// Solid colour that fades out over the outer 14% of the string at both ends.
fn string_paint(
    left_x: f32,
    scale: f32,
    rgb: [u8; 3],
    alpha: f32,
    accent: Accent,
    time: AccentTime,
) -> Paint<'static> {
    let at = |u: f32, a: f32| GradientStop::new(u, rgba(accent.tint(rgb, u, time), a));
    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.shader = LinearGradient::new(
        Point::from_xy(left_x, 0.0),
        Point::from_xy(left_x + STRING_W * scale, 0.0),
        vec![
            at(0.0, 0.0),
            at(0.14, alpha),
            at(0.38, alpha),
            at(0.62, alpha),
            at(0.86, alpha),
            at(1.0, 0.0),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    paint
}

/// Value that chases its target like a critically damped spring: no overshoot and no sudden
/// changes of speed, however jumpy the target is.
#[derive(Clone, Copy, Default)]
struct Spring {
    value: f32,
    speed: f32,
}

impl Spring {
    fn step(&mut self, target: f32, dt: f32) {
        // Rises within a syllable, sinks slower.
        let omega = if target > self.value { 34.0 } else { 10.0 };
        let gap = self.value - target;
        let push = (self.speed + omega * gap) * dt;
        let decay = (-omega * dt).exp();
        self.value = (target + (gap + push) * decay).max(0.0);
        self.speed = (self.speed - omega * push) * decay;
    }
}

const STRINGS: usize = 3;
/// Points from the middle of the string to its end; each trails the previous one.
const TRAIL: usize = 12;

/// Turns voice levels into the movement of the strings: loudness bends them in the middle and
/// runs out to both ends, brightness of the sound tightens the wave, louder speech moves it faster.
#[derive(Clone, Copy, Default)]
struct VoiceMotion {
    /// Per string: whole voice, vowels, consonants.
    springs: [Spring; STRINGS],
    trail: [[f32; STRINGS]; TRAIL],
    tone: f32,
    phase: f32,
    overtone_phase: f32,
    glow: f32,
}

impl VoiceMotion {
    /// A listening string is never dead still.
    const IDLE: f32 = 0.05;
    /// Ordinary speech should use most of the height; only its loudest syllables reach the limit.
    const GAIN: f32 = 1.25;
    const TRAIL_LAG: f32 = 0.018;

    /// `voice` is (bands, loudness), or `None` when nothing is being recorded.
    fn advance(&mut self, dt: f32, voice: Option<([f32; LEVEL_BANDS], f32)>) {
        let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
        let (targets, tone) = match voice {
            Some((bands, loudness)) => {
                let (body, air) = (mean(&bands[..5]), mean(&bands[5..]));
                let levels = [loudness, body, air].map(|v| (v * Self::GAIN).clamp(Self::IDLE, 1.0));
                (levels, air / (body + air + 0.05))
            }
            None => ([0.0; STRINGS], self.tone),
        };
        for (spring, target) in self.springs.iter_mut().zip(targets) {
            spring.step(target, dt);
        }
        let mut ahead = self.springs.map(|s| s.value);
        let k = 1.0 - (-dt / Self::TRAIL_LAG).exp();
        for point in &mut self.trail {
            for (v, a) in point.iter_mut().zip(ahead) {
                *v += (a - *v) * k;
            }
            ahead = *point;
        }
        let level = self.springs[0].value;
        // Only a sounding voice sets the tone; pauses keep the last one.
        self.tone += (tone - self.tone) * (1.0 - (-dt * 5.0 * level).exp());
        self.glow += (level - self.glow) * (1.0 - (-dt * 7.0).exp());
        self.phase = (self.phase + dt * (1.1 + 8.0 * level)) % TAU;
        self.overtone_phase = (self.overtone_phase + dt * (1.7 + 11.0 * level)) % TAU;
    }

    /// Vertical offset (logical px) of string `k` at `u` in 0..=1 along its length.
    fn offset(&self, u: f32, k: usize) -> f32 {
        // The back string mirrors the front one, so together they read as one twisting ribbon.
        const SWING: [f32; STRINGS] = [1.0, 0.72, -0.8];
        let x = u - 0.5;
        let d = (x.abs() * 2.0).min(1.0);
        let at = d * (TRAIL - 1) as f32;
        let i = (at as usize).min(TRAIL - 2);
        let level = self.trail[i][k] + (self.trail[i + 1][k] - self.trail[i][k]) * (at - i as f32);
        let env = (1.0 - d * d).powf(1.5);
        let turns = TAU * (2.3 + 1.6 * self.tone);
        let lag = k as f32 * 0.45;
        let wave = 0.86 * (turns * x - self.phase + lag).sin()
            + 0.14 * (turns * 1.8 * x - self.overtone_phase + lag * 1.6).sin();
        STRING_REACH * SWING[k] * level * env * wave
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

fn draw_strings(
    pixmap: &mut Pixmap,
    left_x: f32,
    cy: f32,
    scale: f32,
    motion: &VoiceMotion,
    alpha: f32,
    accent: Accent,
    time: AccentTime,
    mask: &Mask,
) {
    const STEPS: usize = 96;
    const BLUE: [u8; 3] = [0x2F, 0x5B, 0xFF];
    const SKY: [u8; 3] = [0x5C, 0x80, 0xFF];
    const ICE: [u8; 3] = [0xDC, 0xE5, 0xFF];
    let points: [Vec<(f32, f32)>; STRINGS] = std::array::from_fn(|k| {
        (0..=STEPS)
            .map(|i| {
                let u = i as f32 / STEPS as f32;
                (left_x + STRING_W * scale * u, cy + motion.offset(u, k) * scale)
            })
            .collect()
    });
    let paint = |rgb, a: f32| {
        let mut p = string_paint(left_x, scale, rgb, a * alpha, accent, time);
        p.blend_mode = BlendMode::Screen;
        p
    };

    // Sheer light between the strings: this is what makes three lines one body.
    for (k, rgb, a) in [(2, BLUE, 0.50), (1, SKY, 0.34)] {
        let mut pb = PathBuilder::new();
        trace(&mut pb, points[0].iter().copied());
        trace(&mut pb, points[k].iter().rev().copied());
        pb.close();
        if let Some(path) = pb.finish() {
            pixmap.fill_path(&path, &paint(rgb, a), FillRule::Winding, Transform::identity(), Some(mask));
        }
    }
    // Back to front: (string, colour, alpha, width). The front string sits on a soft halo.
    for (k, rgb, a, width) in [
        (2, BLUE, 0.85, 1.4),
        (1, SKY, 0.85, 1.4),
        (0, BLUE, 0.22, 7.0),
        (0, SKY, 0.30, 3.8),
        (0, ICE, 1.0, 1.8),
    ] {
        let mut pb = PathBuilder::new();
        trace(&mut pb, points[k].iter().copied());
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(
                &path,
                &paint(rgb, a),
                &round_stroke(width * scale),
                Transform::identity(),
                Some(mask),
            );
        }
    }
}

/// Taut dim string with a 70px bright dash running left to right once per cycle.
fn draw_processing_string(
    pixmap: &mut Pixmap,
    left_x: f32,
    cy: f32,
    scale: f32,
    progress: f32,
    alpha: f32,
    accent: Accent,
    time: AccentTime,
    mask: &Mask,
) {
    const DASH: f32 = 70.0;
    let mut line = |from: f32, to: f32, rgb: [u8; 3], width: f32| {
        let mut pb = PathBuilder::new();
        pb.move_to(left_x + from * scale, cy);
        pb.line_to(left_x + to * scale, cy);
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(
                &path,
                &string_paint(left_x, scale, rgb, alpha, accent, time),
                &round_stroke(width * scale),
                Transform::identity(),
                Some(mask),
            );
        }
    };
    line(0.0, STRING_W, [0x2A, 0x3D, 0x80], 1.6);
    let start = -DASH + (STRING_W + DASH) * progress;
    let (from, to) = (start.max(0.0), (start + DASH).min(STRING_W));
    if to > from + 0.5 {
        line(from, to, [0xA9, 0xBD, 0xFF], 2.0);
    }
}

fn ease_out_quart(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

fn build_rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn measure_text_width(font: &Font, text: &str, px: f32) -> f32 {
    text.chars().map(|ch| font.metrics(ch, px).advance_width).sum()
}

/// Baseline that centres capitals and digits on `cy`.
fn centered_baseline(font: &Font, px: f32, cy: f32) -> f32 {
    cy + font.metrics('0', px).bounds.height * 0.5
}

#[allow(clippy::too_many_arguments)]
fn draw_text_left(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    px: f32,
    start_x: f32,
    cy: f32,
    rgb: [u8; 3],
    opacity: f32,
) {
    let baseline = centered_baseline(font, px, cy);
    let mut pen_x = start_x;
    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        blit_glyph(pixmap, &metrics, &bitmap, pen_x, baseline, rgb, opacity);
        pen_x += metrics.advance_width;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_centered_text(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    px: f32,
    cx: f32,
    cy: f32,
    rgb: [u8; 3],
    opacity: f32,
) {
    let total_w = measure_text_width(font, text, px);
    draw_text_left(pixmap, font, text, px, cx - total_w * 0.5, cy, rgb, opacity);
}

#[allow(clippy::too_many_arguments)]
fn draw_timer_right(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    px: f32,
    right_x: f32,
    cy: f32,
    rgb: [u8; 3],
    opacity: f32,
) {
    // Fixed tabular digit advance so timer never shifts horizontally.
    let digit_adv = font.metrics('0', px).advance_width;
    let colon_adv = font.metrics(':', px).advance_width;
    let total_w: f32 = text
        .chars()
        .map(|ch| if ch == ':' { colon_adv } else { digit_adv })
        .sum();
    let baseline = centered_baseline(font, px, cy);
    let mut pen_x = right_x - total_w;
    for ch in text.chars() {
        let cell_w = if ch == ':' { colon_adv } else { digit_adv };
        let (metrics, bitmap) = font.rasterize(ch, px);
        let offset = (cell_w - metrics.advance_width) * 0.5;
        blit_glyph(pixmap, &metrics, &bitmap, pen_x + offset, baseline, rgb, opacity);
        pen_x += cell_w;
    }
}

fn blit_glyph(
    pixmap: &mut Pixmap,
    metrics: &fontdue::Metrics,
    bitmap: &[u8],
    pen_x: f32,
    baseline: f32,
    rgb: [u8; 3],
    opacity: f32,
) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let gx = (pen_x + metrics.xmin as f32).round() as i32;
    let gy = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;
    for row in 0..metrics.height {
        let py = gy + row as i32;
        if py < 0 || py >= ph {
            continue;
        }
        for col in 0..metrics.width {
            let px_i = gx + col as i32;
            if px_i < 0 || px_i >= pw {
                continue;
            }
            let cov = bitmap[row * metrics.width + col] as f32 / 255.0;
            let a = (cov * opacity).clamp(0.0, 1.0);
            if a <= 0.001 {
                continue;
            }
            let idx = ((py * pw + px_i) * 4) as usize;
            let inv = 1.0 - a;
            let dst_r = data[idx] as f32 / 255.0;
            let dst_g = data[idx + 1] as f32 / 255.0;
            let dst_b = data[idx + 2] as f32 / 255.0;
            let dst_a = data[idx + 3] as f32 / 255.0;

            let out_a = (a + dst_a * inv).clamp(0.0, 1.0);
            let out_r = (rgb[0] as f32 / 255.0) * a + dst_r * inv;
            let out_g = (rgb[1] as f32 / 255.0) * a + dst_g * inv;
            let out_b = (rgb[2] as f32 / 255.0) * a + dst_b * inv;

            data[idx] = (out_r.clamp(0.0, 1.0) * 255.0) as u8;
            data[idx + 1] = (out_g.clamp(0.0, 1.0) * 255.0) as u8;
            data[idx + 2] = (out_b.clamp(0.0, 1.0) * 255.0) as u8;
            data[idx + 3] = (out_a * 255.0) as u8;
        }
    }
}

unsafe fn monitor_placement(
    target_hwnd: HWND,
    position: OverlayPosition,
) -> (i32, i32, u32, u32, f32) {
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
    // The canvas is taller than the pill; only the pill itself keeps the gap to the screen edge.
    let shadow_room = ((CANVAS_LOGICAL_H - PILL_H) * 0.5 * scale).round() as i32;
    let gap = (PILL_EDGE_GAP * scale).round() as i32;
    let y = match position {
        OverlayPosition::Bottom => work.bottom - h as i32 + shadow_room - gap,
        OverlayPosition::Top => work.top - shadow_room + gap,
    };
    (x, y, w, h, scale)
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
    let mut cur_x = 0i32;
    let mut cur_y = 0i32;
    let mut cur_w = CANVAS_LOGICAL_W as u32;
    let mut cur_h = CANVAS_LOGICAL_H as u32;
    let mut cur_scale = 1.0f32;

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
                renderer.position = pos;
                renderer.accent = shared.accent.lock().map(|a| *a).unwrap_or_default();

                if renderer.visibility <= 0.01 {
                    renderer.animations_enabled = windows_animations_enabled();
                    let target_raw = shared.target_hwnd.lock().map(|g| *g).unwrap_or(0);
                    let target_hwnd = HWND(target_raw as *mut std::ffi::c_void);
                    let (x, y, w, h, scale) = unsafe { monitor_placement(target_hwnd, pos) };
                    cur_x = x;
                    cur_y = y;
                    cur_w = w;
                    cur_h = h;
                    cur_scale = scale;
                    unsafe {
                        let _ = ShowWindowNoActivate(hwnd);
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            cur_x,
                            cur_y,
                            cur_w as i32,
                            cur_h as i32,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOSIZE,
                        );
                    }
                }
                renderer.set_target_mode(desired);
                renderer.target_visibility = 1.0;
            }

            let pixmap = renderer.render_frame(cur_w, cur_h, cur_scale, &shared.levels);
            unsafe {
                push_layered_bitmap(hwnd, &pixmap, cur_x, cur_y);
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

    fn count_visible(pm: &Pixmap) -> usize {
        pm.data().chunks_exact(4).filter(|p| p[3] > 20).count()
    }

    #[test]
    fn renders_all_states_without_clipping_at_100_and_150_dpi() {
        let levels = SharedLevels::new();
        levels.set(&[0.55, 0.72, 0.85, 0.90, 0.78, 0.62, 0.50, 0.38, 0.25], 0.65);

        for scale in [1.0_f32, 1.5_f32] {
            let w = (CANVAS_LOGICAL_W * scale).round() as u32;
            let h = (CANVAS_LOGICAL_H * scale).round() as u32;
            let mut r = Renderer::new();
            r.animations_enabled = false;
            r.target_visibility = 1.0;

            for mode in [
                OverlayMode::Recording,
                OverlayMode::Processing,
                OverlayMode::Done,
                OverlayMode::Notice("Copied (admin window)".to_string()),
            ] {
                r.set_target_mode(mode.clone());
                let pm = r.render_frame_dt(w, h, scale, &levels, 0.05);
                assert!(
                    count_visible(&pm) > 1000,
                    "state {mode:?} at scale {scale} rendered empty"
                );
                assert!(
                    border_max_alpha(&pm) < 12,
                    "state {mode:?} at scale {scale} clipped at canvas edge (max alpha {})",
                    border_max_alpha(&pm)
                );
            }
        }
    }

    #[test]
    fn listening_pill_matches_design_size() {
        let mut r = Renderer::new();
        r.animations_enabled = false;
        r.target_visibility = 1.0;
        r.set_target_mode(OverlayMode::Recording);
        let (w, h) = (CANVAS_LOGICAL_W as u32, CANVAS_LOGICAL_H as u32);
        let pm = r.render_frame_dt(w, h, 1.0, &SharedLevels::new(), 0.016);
        let solid = |x: u32, y: u32| pm.pixel(x, y).is_some_and(|p| p.alpha() == 255);
        assert_eq!((0..w).filter(|&x| solid(x, h / 2)).count(), PILL_FULL_W as usize);
        assert_eq!((0..h).filter(|&y| solid(w / 2, y)).count(), PILL_H as usize);
    }

    /// Runs the motion at 60 fps on a steady voice and returns it with the largest offset seen.
    fn speak(motion: &mut VoiceMotion, level: Option<f32>, secs: f32) -> f32 {
        let mut peak = 0.0_f32;
        for _ in 0..(secs * 60.0) as usize {
            motion.advance(1.0 / 60.0, level.map(|l| ([l; LEVEL_BANDS], l)));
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
        assert!(loud + 1.0 < PILL_H * 0.5 - 1.0, "loud {loud}px");
        speak(&mut m, None, 1.5);
        assert!(speak(&mut m, None, 0.1) < 0.1, "strings should come to rest");
    }

    #[test]
    fn a_jumpy_level_never_jerks_the_strings() {
        let mut m = VoiceMotion::default();
        let mut prev = 0.0;
        for i in 0..240 {
            let level = if (i / 2) % 2 == 0 { 1.0 } else { 0.1 };
            m.advance(1.0 / 60.0, Some(([level; LEVEL_BANDS], level)));
            let now = m.trail[0][0];
            assert!((now - prev).abs() < 0.25, "level jumped by {} in one frame", now - prev);
            prev = now;
        }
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
    fn notice_width_is_clamped() {
        let r = Renderer::new();
        let short_w = r.desired_pill_width(&OverlayMode::Notice("Hi".into()));
        let long_w = r.desired_pill_width(&OverlayMode::Notice("X".repeat(200)));
        assert!(short_w >= 150.0);
        assert!(long_w <= 380.0);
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
