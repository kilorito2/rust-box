//! Reads the code on the computer's screen from what the camera sees.

/// The text of the QR code in a picture in shades of gray, if there is one. `stride` is how
/// many bytes each row takes, which may be more than its width.
pub fn read_code(gray: &[u8], width: usize, height: usize, stride: usize) -> Option<String> {
    if width == 0 || height == 0 || stride < width || gray.len() < stride.checked_mul(height - 1)?.checked_add(width)? {
        return None;
    }
    let mut picture = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| gray[y * stride + x]);
    picture.detect_grids().into_iter().find_map(|grid| grid.decode().ok().map(|(_, text)| text))
}
