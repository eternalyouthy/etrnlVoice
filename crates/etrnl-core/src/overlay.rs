use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fontdue::{Font, FontSettings};
use tiny_skia::{
    Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetMonitorInfoW, HBITMAP, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, MDT_EFFECTIVE_DPI, GetDpiForMonitor};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST,
    KillTimer, MSG, PostMessageW, PostThreadMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer, SetWindowPos, TranslateMessage,
    ULW_ALPHA, UpdateLayeredWindow, WM_APP, WM_QUIT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::audio::{LEVEL_BANDS, SharedLevels};
use crate::state::OverlayPosition;

const WM_OVERLAY_UPDATE: u32 = WM_APP + 17;
const TIMER_ID: usize = 1;
const FRAME_MS: u32 = 16;

// Logical canvas size (slightly larger than the pill to fit soft drop shadow cleanly).
const CANVAS_LOGICAL_W: f32 = 248.0;
const CANVAS_LOGICAL_H: f32 = 64.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayMode {
    Hidden,
    Recording,
    Processing,
    Notice(String),
}

struct SharedOverlayState {
    mode: Mutex<OverlayMode>,
    position: AtomicU8,
    target_hwnd: Mutex<isize>,
    notice_until: Mutex<Option<Instant>>,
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
            target_hwnd: Mutex::new(0),
            notice_until: Mutex::new(None),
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

    pub fn set_target_hwnd(&self, hwnd: isize) {
        if let Ok(mut g) = self.shared.target_hwnd.lock() {
            *g = hwnd;
        }
    }

    pub fn set_mode(&self, mode: OverlayMode) {
        if let Ok(mut g) = self.shared.mode.lock() {
            *g = mode.clone();
        }
        if let Ok(mut nu) = self.shared.notice_until.lock() {
            *nu = match mode {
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

fn load_system_font() -> Option<Font> {
    for path in [
        "C:\\Windows\\Fonts\\segoeuib.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                return Some(font);
            }
        }
    }
    None
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct Renderer {
    font: Option<Font>,
    display_mode: OverlayMode,
    visibility: f32,
    target_visibility: f32,
    phase: f32,
    smooth_bars: [f32; LEVEL_BANDS],
    last_tick: Instant,
}

impl Renderer {
    fn new() -> Self {
        Self {
            font: load_system_font(),
            display_mode: OverlayMode::Hidden,
            visibility: 0.0,
            target_visibility: 0.0,
            phase: 0.0,
            smooth_bars: [0.0; LEVEL_BANDS],
            last_tick: Instant::now(),
        }
    }

    fn desired_pill_width(&self) -> f32 {
        match &self.display_mode {
            OverlayMode::Notice(text) => {
                let est = 32.0 + text.chars().count() as f32 * 6.8;
                est.clamp(128.0, 224.0)
            }
            OverlayMode::Recording => 144.0,
            OverlayMode::Processing => 116.0,
            OverlayMode::Hidden => 116.0,
        }
    }

    fn render_frame(&mut self, width: u32, height: u32, scale: f32, levels: &SharedLevels) -> Pixmap {
        let mut pixmap = Pixmap::new(width, height).expect("valid overlay pixmap");
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;

        let anim_speed = if self.target_visibility > self.visibility {
            1.0 / 0.13
        } else {
            1.0 / 0.11
        };
        if self.visibility < self.target_visibility {
            self.visibility = (self.visibility + dt * anim_speed).min(self.target_visibility);
        } else if self.visibility > self.target_visibility {
            self.visibility = (self.visibility - dt * anim_speed).max(self.target_visibility);
        }
        self.phase += dt * 4.4;

        let eased = ease_out_cubic(self.visibility);
        if eased <= 0.005 {
            return pixmap;
        }

        let target_w = self.desired_pill_width();
        let pill_w = (target_w * (0.88 + 0.12 * eased)) * scale;
        let pill_h = 38.0 * scale;
        let cx = width as f32 * 0.5;
        let cy = height as f32 * 0.5 + (1.0 - eased) * 7.0 * scale;
        let x0 = cx - pill_w * 0.5;
        let y0 = cy - pill_h * 0.5;
        let radius = pill_h * 0.5;

        // Soft layered ambient shadow.
        for (spread, alpha, dy) in [
            (7.0, 0.12, 5.0),
            (4.0, 0.16, 3.0),
            (1.5, 0.22, 1.5),
        ] {
            let s = spread * scale;
            draw_rounded_rect(
                &mut pixmap,
                x0 - s,
                y0 - s * 0.6 + dy * scale,
                pill_w + s * 2.0,
                pill_h + s * 1.4,
                radius + s,
                Color::from_rgba(0.0, 0.0, 0.0, alpha * eased).unwrap(),
            );
        }

        // Main dark capsule body.
        draw_rounded_rect(
            &mut pixmap,
            x0,
            y0,
            pill_w,
            pill_h,
            radius,
            Color::from_rgba(0.055, 0.055, 0.072, 0.93 * eased).unwrap(),
        );

        // Subtle crisp glass border.
        stroke_rounded_rect(
            &mut pixmap,
            x0 + 0.5 * scale,
            y0 + 0.5 * scale,
            pill_w - scale,
            pill_h - scale,
            radius - 0.5 * scale,
            1.0 * scale,
            Color::from_rgba(1.0, 1.0, 1.0, 0.15 * eased).unwrap(),
        );

        match &self.display_mode.clone() {
            OverlayMode::Recording => {
                // Pulsing warm coral-red dot on the left side.
                let pulse = 0.5 + 0.5 * self.phase.sin();
                let dot_cx = x0 + 21.0 * scale;
                let dot_cy = cy;
                draw_circle(
                    &mut pixmap,
                    dot_cx,
                    dot_cy,
                    (6.0 + pulse * 2.5) * scale,
                    Color::from_rgba(0.98, 0.34, 0.34, (0.18 + 0.10 * pulse) * eased).unwrap(),
                );
                draw_circle(
                    &mut pixmap,
                    dot_cx,
                    dot_cy,
                    3.6 * scale,
                    Color::from_rgba(0.99, 0.38, 0.38, 0.98 * eased).unwrap(),
                );

                // 9 smooth live waveform bars driven by microphone energy.
                let live = levels.snapshot();
                let bar_w = 3.0 * scale;
                let gap = 5.4 * scale;
                let total_w = (LEVEL_BANDS - 1) as f32 * gap;
                let start_x = cx + 9.0 * scale - total_w * 0.5;
                let min_h = 4.0 * scale;
                let max_h = 20.0 * scale;

                for i in 0..LEVEL_BANDS {
                    let env = 0.65 + 0.35 * (1.0 - ((i as f32 - 4.0).abs() / 4.5));
                    let target = (live[i] * env).clamp(0.0, 1.0);
                    let rate = if target > self.smooth_bars[i] { 0.45 } else { 0.22 };
                    self.smooth_bars[i] = self.smooth_bars[i] * (1.0 - rate) + target * rate;
                    let idle_breath = 0.08 * (0.5 + 0.5 * (self.phase * 0.9 + i as f32 * 0.65).sin());
                    let amp = (self.smooth_bars[i] + idle_breath).clamp(0.0, 1.0);
                    let bh = min_h + (max_h - min_h) * amp;
                    let bx = start_x + i as f32 * gap - bar_w * 0.5;
                    let by = cy - bh * 0.5;
                    let alpha = (0.72 + 0.28 * amp) * eased;
                    draw_rounded_rect(
                        &mut pixmap,
                        bx,
                        by,
                        bar_w,
                        bh,
                        bar_w * 0.5,
                        Color::from_rgba(0.96, 0.96, 0.98, alpha).unwrap(),
                    );
                }
            }
            OverlayMode::Processing => {
                // Smooth traveling indigo-white shimmer wave across 7 bars.
                let count = 7usize;
                let bar_w = 3.2 * scale;
                let gap = 7.2 * scale;
                let start_x = cx - ((count - 1) as f32 * gap) * 0.5;
                for i in 0..count {
                    let wave = (0.5 + 0.5 * (self.phase * 1.4 - i as f32 * 0.72).sin()).powf(1.8);
                    let bh = (5.0 + 13.5 * wave) * scale;
                    let bx = start_x + i as f32 * gap - bar_w * 0.5;
                    let by = cy - bh * 0.5;
                    let r = 0.64 + 0.34 * wave;
                    let g = 0.70 + 0.28 * wave;
                    let b = 0.99;
                    draw_rounded_rect(
                        &mut pixmap,
                        bx,
                        by,
                        bar_w,
                        bh,
                        bar_w * 0.5,
                        Color::from_rgba(r, g, b, (0.48 + 0.52 * wave) * eased).unwrap(),
                    );
                }
            }
            OverlayMode::Notice(text) => {
                if let Some(ref font) = self.font {
                    draw_centered_text(
                        &mut pixmap,
                        font,
                        text,
                        12.5 * scale,
                        cx,
                        cy,
                        [244, 244, 248],
                        eased,
                    );
                }
            }
            OverlayMode::Hidden => {}
        }

        pixmap
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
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

fn draw_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    if let Some(path) = build_rounded_rect(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    stroke_w: f32,
    color: Color,
) {
    if let Some(path) = build_rounded_rect(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_w,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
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
    let mut glyphs = Vec::with_capacity(text.len());
    let mut total_w = 0.0_f32;
    let mut max_ascent = 0.0_f32;
    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let top = metrics.height as f32 + metrics.ymin as f32;
        if top > max_ascent {
            max_ascent = top;
        }
        total_w += metrics.advance_width;
        glyphs.push((metrics, bitmap));
    }
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let mut pen_x = cx - total_w * 0.5;
    let baseline = cy + max_ascent * 0.36;

    for (metrics, bitmap) in glyphs {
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
        pen_x += metrics.advance_width;
    }
}

unsafe fn monitor_placement(target_hwnd: HWND, position: OverlayPosition) -> (i32, i32, u32, u32, f32) {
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
    let y = match position {
        OverlayPosition::Bottom => work.bottom - h as i32 - (16.0 * scale).round() as i32,
        OverlayPosition::Top => work.top + (12.0 * scale).round() as i32,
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
    let mut timer_running = false;
    let mut cur_x = 0i32;
    let mut cur_y = 0i32;
    let mut cur_w = CANVAS_LOGICAL_W as u32;
    let mut cur_h = CANVAS_LOGICAL_H as u32;
    let mut cur_scale = 1.0f32;

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if msg.message == WM_OVERLAY_UPDATE || msg.message == WM_TIMER {
            // Auto-expire notices after 1.5 s.
            let expired = shared
                .notice_until
                .lock()
                .ok()
                .and_then(|nu| *nu)
                .map(|until| Instant::now() >= until)
                .unwrap_or(false);
            if expired {
                if let Ok(mut m) = shared.mode.lock() {
                    if matches!(*m, OverlayMode::Notice(_)) {
                        *m = OverlayMode::Hidden;
                    }
                }
                if let Ok(mut nu) = shared.notice_until.lock() {
                    *nu = None;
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
                if renderer.visibility <= 0.01 {
                    let target_raw = shared.target_hwnd.lock().map(|g| *g).unwrap_or(0);
                    let target_hwnd = HWND(target_raw as *mut std::ffi::c_void);
                    let pos = if shared.position.load(Ordering::Relaxed) == 1 {
                        OverlayPosition::Top
                    } else {
                        OverlayPosition::Bottom
                    };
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
                renderer.display_mode = desired;
                renderer.target_visibility = 1.0;
            }

            let pixmap = renderer.render_frame(cur_w, cur_h, cur_scale, &shared.levels);
            unsafe {
                push_layered_bitmap(hwnd, &pixmap, cur_x, cur_y);
            }

            if renderer.target_visibility == 0.0 && renderer.visibility <= 0.005 {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd, SW_HIDE);
                    if timer_running {
                        let _ = KillTimer(Some(hwnd), TIMER_ID);
                        timer_running = false;
                    }
                }
                renderer.display_mode = OverlayMode::Hidden;
            } else if !timer_running {
                unsafe {
                    SetTimer(Some(hwnd), TIMER_ID, FRAME_MS, None);
                }
                timer_running = true;
            }
            continue;
        }

        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if timer_running {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ID);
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
