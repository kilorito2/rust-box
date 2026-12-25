//! Draws the program's logo: an open box with a cloud peeking out.

/// Red, green, blue and opacity.
pub type Rgba = [u8; 4];

/// Builds an opaque color from 0xRRGGBB.
pub const fn rgb(v: u32) -> Rgba {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]
}

const CLEAR: Rgba = [0; 4];

/// The colors of the drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub cloud: Rgba,
    pub left: Rgba,
    pub right: Rgba,
}

/// The usual look.
pub const RUST: Look = Look { cloud: rgb(0xf0803c), left: rgb(0xf4f4f4), right: rgb(0xbdbdbd) };
/// Something failed.
pub const PROBLEM: Look = Look { cloud: rgb(0xf4f4f4), left: rgb(0xf04438), right: rgb(0xb42318) };

/// The color on a 64 × 64 canvas, transparent outside the drawing. The cloud goes
/// `sunk` units down into the box: from 32 on it can't be seen. It's the same drawing
/// as the panel's `icon.svg`.
pub fn open_box(x: f64, y: f64, look: &Look, sunk: f64) -> Rgba {
    let d = (x - 32.0).abs(); // distance to the middle edge
    let rim = 40.5 - (d - 1.0) * 9.5 / 20.0; // rim of the box, lower in the center
    if d > 1.0 && d < 21.0 && y > rim && y < rim + 16.5 {
        return if x < 32.0 { look.left } else { look.right };
    }
    let u = y - sunk;
    let circle = |cx: f64, cy: f64, r: f64| (x - cx).hypot(u - cy) <= r;
    let cloud = circle(21.5, 26.0, 8.5) || circle(32.5, 19.5, 11.5) || circle(43.5, 26.5, 7.5) || (x > 21.5 && x < 43.5 && u > 24.0);
    if y < rim - 2.5 && cloud { look.cloud } else { CLEAR }
}

/// The box on its dark, rounded background, as in the program's icon.
pub fn tile(x: f64, y: f64, look: &Look) -> Rgba {
    let (dx, dy) = ((15.0 - x).max(x - 49.0), (15.0 - y).max(y - 49.0));
    if dx > 0.0 && dy > 0.0 && dx.hypot(dy) > 15.0 {
        return CLEAR;
    }
    let front = open_box(x, y, look, 0.0);
    if front[3] > 0 {
        return front;
    }
    background(y / 64.0)
}

/// The background at a height from 0 to 1: from #2b2b2b to #121212.
pub fn background(k: f64) -> Rgba {
    let v = (43.0 - k * 25.0) as u8;
    [v, v, v, 255]
}

/// Paints a `size` × `size` image, row by row, taking `samples` × `samples` points in
/// each pixel to smooth the edges. The colors aren't multiplied by their opacity.
pub fn draw(size: usize, samples: usize, at: impl Fn(f64, f64) -> Rgba) -> Vec<u8> {
    let scale = 64.0 / (size * samples) as f64;
    let mut out = Vec::with_capacity(size * size * 4);
    for py in 0..size {
        for px in 0..size {
            let mut sum = [0.0; 4];
            for s in 0..samples * samples {
                let (sx, sy) = (s % samples, s / samples);
                let c = at(((px * samples + sx) as f64 + 0.5) * scale, ((py * samples + sy) as f64 + 0.5) * scale);
                let a = f64::from(c[3]);
                for i in 0..3 {
                    sum[i] += f64::from(c[i]) * a;
                }
                sum[3] += a;
            }
            let a = sum[3];
            let color = |v: f64| if a > 0.0 { (v / a + 0.5) as u8 } else { 0 };
            out.extend([color(sum[0]), color(sum[1]), color(sum[2]), (a / (samples * samples) as f64 + 0.5) as u8]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cloud_hides_in_the_box() {
        let shows = |sunk| draw(64, 1, |x, y| open_box(x, y, &RUST, sunk)).chunks(4).any(|p| p == RUST.cloud);
        assert!(shows(0.0) && shows(20.0) && !shows(32.0));
    }

    #[test]
    fn the_tile_has_round_corners() {
        let icon = draw(16, 4, |x, y| tile(x, y, &RUST));
        assert_eq!(icon.len(), 16 * 16 * 4);
        assert!(icon[3] < 40 && icon[(8 * 16 + 1) * 4 + 3] == 255);
    }
}
