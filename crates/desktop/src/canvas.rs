//! Draws shapes with smooth edges, which plain GDI can't do.

use rustbox_logo::Rgba;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DrawTextW, HDC, HFONT, SelectObject, SetBkMode, SetDIBitsToDevice,
    SetTextColor,
};

/// An opaque image.
pub(crate) struct Canvas {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pixels: Vec<Rgba>,
}

impl Canvas {
    pub(crate) fn new(width: usize, height: usize, color: Rgba) -> Canvas {
        Canvas { width, height, pixels: vec![color; width * height] }
    }

    /// Paints wherever `distance` is negative: how far a point is from the shape.
    fn each(&mut self, color: Rgba, distance: impl Fn(f64, f64) -> f64) {
        for (i, pixel) in self.pixels.iter_mut().enumerate() {
            let (x, y) = (i % self.width, i / self.width);
            let a = (0.5 - distance(x as f64 + 0.5, y as f64 + 0.5)).clamp(0.0, 1.0);
            if a > 0.0 {
                *pixel = mix(*pixel, color, a);
            }
        }
    }

    /// A filled box with its border inside.
    pub(crate) fn rounded(&mut self, shape: Round, face: Rgba, line: Rgba, border: f64) {
        self.each(line, |x, y| shape.distance(x, y));
        self.each(face, |x, y| shape.distance(x, y) + border);
    }

    pub(crate) fn outline(&mut self, shape: Round, color: Rgba, thick: f64) {
        self.each(color, |x, y| {
            let d = shape.distance(x, y);
            d.max(-d - thick)
        });
    }

    pub(crate) fn line(&mut self, (x1, y1): (f64, f64), (x2, y2): (f64, f64), thick: f64, color: Rgba) {
        let (dx, dy) = (x2 - x1, y2 - y1);
        self.each(color, |x, y| {
            let t = (((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            (x - x1 - t * dx).hypot(y - y1 - t * dy) - thick / 2.0
        });
    }

    /// Copies the image to a window.
    pub(crate) fn show(&self, dc: HDC, x: i32, y: i32) {
        if self.pixels.is_empty() {
            return;
        }
        let bits: Vec<[u8; 4]> = self.pixels.iter().map(|&[r, g, b, _]| [b, g, r, 0]).collect(); // Windows wants blue first
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: self.width as i32,
            biHeight: -(self.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: head, ..Default::default() };
        let (width, height) = (self.width as u32, self.height as u32);
        // SAFETY: `bits` holds the width × height pixels that `info` announces.
        unsafe { SetDIBitsToDevice(dc, x, y, width, height, 0, 0, 0, height, bits.as_ptr().cast(), &info, DIB_RGB_COLORS) };
    }
}

/// A box with round corners.
#[derive(Clone, Copy)]
pub(crate) struct Round {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) radius: f64,
}

impl Round {
    fn distance(&self, x: f64, y: f64) -> f64 {
        let (w, h, r) = (self.width / 2.0, self.height / 2.0, self.radius);
        let (dx, dy) = ((x - self.x - w).abs() - w + r, (y - self.y - h).abs() - h + r);
        dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
    }
}

/// Goes from `a` to `b` as `k` goes from 0 to 1.
pub(crate) fn mix(a: Rgba, b: Rgba, k: f64) -> Rgba {
    let m = |i: usize| (f64::from(a[i]) * (1.0 - k) + f64::from(b[i]) * k + 0.5) as u8;
    [m(0), m(1), m(2), 255]
}

/// A color the way GDI wants it.
pub(crate) fn color_ref([r, g, b, _]: Rgba) -> COLORREF {
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

pub(crate) fn fill(dc: HDC, r: RECT, color: Rgba) {
    Canvas::new((r.right - r.left).max(0) as usize, (r.bottom - r.top).max(0) as usize, color).show(dc, r.left, r.top);
}

pub(crate) fn draw_text(dc: HDC, text: &str, font: HFONT, color: Rgba, mut r: RECT, how: DRAW_TEXT_FORMAT) {
    const TRANSPARENT: BACKGROUND_MODE = BACKGROUND_MODE(1);
    let mut text: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `text` and `r` outlive the call, and `how` never asks to change the text.
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, color_ref(color));
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut text, &mut r, how);
        SelectObject(dc, old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustbox_logo::rgb;

    #[test]
    fn shapes() {
        let (back, face, line) = (rgb(0), rgb(0xffffff), rgb(0xff0000));
        let mut c = Canvas::new(20, 10, back);
        c.rounded(Round { x: 0.0, y: 0.0, width: 20.0, height: 10.0, radius: 4.0 }, face, line, 1.0);
        assert_eq!((c.pixels[0], c.pixels[10], c.pixels[5 * 20 + 10]), (back, line, face)); // corner, edge and center
        c.line((2.0, 5.5), (18.0, 5.5), 1.0, back);
        assert_eq!(c.pixels[5 * 20 + 10], back);
    }
}
