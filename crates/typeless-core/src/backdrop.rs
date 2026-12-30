//! How light the screen is behind the overlay, so the overlay can pick colours that show on it.

use std::thread;

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};

const COLUMNS: usize = 45;

/// Lightness (0..=1) of what lies behind the overlay, column by column from left to right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Backdrop([f32; COLUMNS]);

impl Default for Backdrop {
    fn default() -> Self {
        Self::even(0.1)
    }
}

impl Backdrop {
    pub fn even(lightness: f32) -> Self {
        Self([lightness; COLUMNS])
    }

    /// 0 where colours for a dark background fit, 1 where those for a light one do.
    pub fn light(&self, u: f32) -> f32 {
        let at = (u * COLUMNS as f32 - 0.5).clamp(0.0, (COLUMNS - 1) as f32);
        let i = (at as usize).min(COLUMNS - 2);
        let v = self.0[i] + (self.0[i + 1] - self.0[i]) * (at - i as f32);
        let t = ((v - 0.48) / 0.14).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    pub fn approach(&mut self, target: &Self, k: f32) {
        for (v, t) in self.0.iter_mut().zip(target.0) {
            *v += (t - *v) * k;
        }
    }

    /// Medians over the rows that `wanted` picks: text on a page does not count, the page does.
    fn from_bgra(pixels: &[u8], width: usize, wanted: impl Fn(usize) -> bool) -> Self {
        let mut columns: [Vec<u8>; COLUMNS] = std::array::from_fn(|_| Vec::new());
        for (y, row) in pixels.chunks_exact(width * 4).enumerate().step_by(2) {
            if !wanted(y) {
                continue;
            }
            for (x, p) in row.chunks_exact(4).enumerate().step_by(2) {
                let luma = (p[0] as u32 * 18 + p[1] as u32 * 183 + p[2] as u32 * 54) / 255;
                columns[x * COLUMNS / width].push(luma as u8);
            }
        }
        let medians = columns.map(|mut c| {
            let middle = c.len() / 2;
            if c.is_empty() { 0.1 } else { *c.select_nth_unstable(middle).1 as f32 / 255.0 }
        });
        // Pictures change from column to column; the colours should only follow the broad picture.
        Self(std::array::from_fn(|i| {
            let near = &medians[i.saturating_sub(3)..(i + 4).min(COLUMNS)];
            near.iter().sum::<f32>() / near.len() as f32
        }))
    }
}

/// The overlay canvas on the screen, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

#[derive(Clone, Copy)]
struct Look {
    beneath: Backdrop,
    /// The strips above and below everything the overlay draws.
    beside: Backdrop,
}

impl Look {
    // Logical px from the middle of the canvas. The overlay itself stays within 22.
    const BENEATH: f32 = 16.0;
    const BESIDE: std::ops::Range<f32> = 24.0..38.0;

    fn take(area: Area) -> Option<Self> {
        let reach = (Self::BESIDE.end * area.scale) as i32;
        let height = (reach * 2).min(area.h);
        let pixels = grab_screen(area.x, area.y + (area.h - height) / 2, area.w, height)?;
        let from_middle = |y: usize| ((y as f32 + 0.5) - height as f32 * 0.5).abs() / area.scale;
        Some(Self {
            beneath: Backdrop::from_bgra(&pixels, area.w as usize, |y| from_middle(y) < Self::BENEATH),
            beside: Backdrop::from_bgra(&pixels, area.w as usize, |y| from_middle(y) >= Self::BESIDE.start),
        })
    }
}

/// Keeps an eye on the screen while the overlay is up. A screen copy also contains the overlay,
/// so what is beneath it is only read before it appears; afterwards the strips beside it tell
/// when something else has moved there.
pub struct BackdropWatcher {
    ask: Sender<Area>,
    seen: Receiver<Look>,
    start: Option<Look>,
}

impl BackdropWatcher {
    pub fn new() -> Self {
        let (ask, asked) = bounded::<Area>(1);
        let (tell, seen) = bounded(1);
        // A screen copy waits for the compositor, which would cost the overlay a frame.
        // The thread ends when the watcher is dropped.
        let _ = thread::Builder::new().name("typeless-backdrop".into()).spawn(move || {
            while let Ok(area) = asked.recv() {
                if let Some(look) = Look::take(area) {
                    let _ = tell.try_send(look);
                }
            }
        });
        Self { ask, seen, start: None }
    }

    /// Call while the overlay is still hidden.
    pub fn begin(&mut self, area: Area) -> Backdrop {
        while self.seen.try_recv().is_ok() {}
        self.start = Look::take(area);
        self.start.map(|l| l.beneath).unwrap_or_default()
    }

    pub fn request(&self, area: Area) {
        if let Err(TrySendError::Disconnected(_)) = self.ask.try_send(area) {
            // Without the thread the colours simply stay as they began.
        }
    }

    pub fn latest(&self) -> Option<Backdrop> {
        let now = self.seen.try_recv().ok()?;
        Some(settle(self.start.as_ref()?, &now.beside))
    }
}

/// Columns whose surroundings changed take the new lightness; the rest keep what was beneath.
fn settle(start: &Look, beside: &Backdrop) -> Backdrop {
    Backdrop(std::array::from_fn(|i| {
        if (beside.0[i] - start.beside.0[i]).abs() > 0.12 { beside.0[i] } else { start.beneath.0[i] }
    }))
}

/// Copies part of the screen as top-down BGRA. Used for its lightness only and never kept.
fn grab_screen(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut pixels = None;
        if let Ok(dib) = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(memory, dib.into());
            if BitBlt(memory, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok() && !bits.is_null() {
                let _ = GdiFlush();
                pixels = Some(std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec());
            }
            SelectObject(memory, old);
            let _ = DeleteObject(dib.into());
        }
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 90x40 page: left half dark, right half white, with "text" on every fifth row.
    fn page() -> Vec<u8> {
        (0..40 * 90)
            .flat_map(|i| {
                let (x, y) = (i % 90, i / 90);
                let paper = if x < 45 { 20 } else { 255 };
                let v = if y % 5 == 0 { 128 } else { paper };
                [v, v, v, 255]
            })
            .collect()
    }

    #[test]
    fn sees_the_page_not_the_text_on_it() {
        let b = Backdrop::from_bgra(&page(), 90, |_| true);
        assert_eq!((b.light(0.2), b.light(0.8)), (0.0, 1.0));
    }

    #[test]
    fn only_a_changed_surrounding_changes_the_colours() {
        // A white input field on a dark page.
        let start = Look { beneath: Backdrop::even(1.0), beside: Backdrop::even(0.1) };
        assert_eq!(settle(&start, &Backdrop::even(0.12)), start.beneath);
        // Another, light window opens there.
        assert_eq!(settle(&start, &Backdrop::even(0.9)), Backdrop::even(0.9));
    }
}
