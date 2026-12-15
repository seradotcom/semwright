//! Platform-neutral geometry for window-relative pointer input and window captures.
//!
//! Everything here is pure so it is unit tested on every host. Coordinates are physical pixels
//! on the virtual desktop (all monitors), the space Windows uses for a per-monitor DPI aware
//! thread. A window capture image maps onto the window's DWM frame bounds: image pixel (0, 0) is
//! the frame's top-left corner, scaled by `image_scale` when the image was reduced.
use semwright_types::{Error, ErrorCode, Result};

/// Largest image edge a caller may request for an agent-facing capture.
pub const MAX_IMAGE_EDGE: u32 = 4096;
/// Smallest image edge a caller may request for an agent-facing capture.
pub const MIN_IMAGE_EDGE: u32 = 256;
/// Default longest edge of an agent-facing capture. Large enough to read UI text, small enough
/// to keep the image affordable for a model.
pub const DEFAULT_IMAGE_EDGE: u32 = 1568;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Result<Self> {
        let width = right
            .checked_sub(left)
            .filter(|w| *w > 0)
            .ok_or_else(|| Error::new(ErrorCode::Unavailable, "Window has no visible area"))?;
        let height = bottom
            .checked_sub(top)
            .filter(|h| *h > 0)
            .ok_or_else(|| Error::new(ErrorCode::Unavailable, "Window has no visible area"))?;
        Ok(Self {
            x: left,
            y: top,
            width,
            height,
        })
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && y >= self.y
            && i64::from(x) < i64::from(self.x) + i64::from(self.width)
            && i64::from(y) < i64::from(self.y) + i64::from(self.height)
    }
}

/// How a capture image relates to the window it was taken from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureMapping {
    /// Window frame size in physical pixels when the capture was taken.
    pub window_width: u32,
    pub window_height: u32,
    /// Image size actually returned.
    pub image_width: u32,
    pub image_height: u32,
}

impl CaptureMapping {
    /// Image pixels per window pixel (1.0 when the image was not reduced).
    pub fn image_scale(&self) -> f64 {
        f64::from(self.image_width) / f64::from(self.window_width.max(1))
    }

    /// Convert a point in image pixels to window frame pixels.
    pub fn image_to_window(&self, x: f64, y: f64) -> Result<(i32, i32)> {
        if !x.is_finite() || !y.is_finite() {
            return Err(Error::invalid("Capture coordinates must be finite"));
        }
        if x < 0.0
            || y < 0.0
            || x >= f64::from(self.image_width)
            || y >= f64::from(self.image_height)
        {
            return Err(Error::invalid(
                "Point lies outside the referenced capture image",
            ));
        }
        let sx = f64::from(self.window_width) / f64::from(self.image_width.max(1));
        let sy = f64::from(self.window_height) / f64::from(self.image_height.max(1));
        // Map to the centre of the covered window pixel block, then clamp inside the window.
        let wx = ((x + 0.5) * sx - 0.5)
            .round()
            .clamp(0.0, f64::from(self.window_width - 1));
        let wy = ((y + 0.5) * sy - 0.5)
            .round()
            .clamp(0.0, f64::from(self.window_height - 1));
        Ok((wx as i32, wy as i32))
    }
}

/// Size of an image whose longest edge is at most `max_edge`, preserving aspect ratio.
pub fn fit_within(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_edge || longest == 0 {
        return (width, height);
    }
    let scale = f64::from(max_edge) / f64::from(longest);
    let w = ((f64::from(width) * scale).round() as u32).clamp(1, max_edge);
    let h = ((f64::from(height) * scale).round() as u32).clamp(1, max_edge);
    (w, h)
}

/// Validate a requested `max_edge` argument.
pub fn image_edge(requested: Option<u64>) -> Result<u32> {
    match requested {
        None => Ok(DEFAULT_IMAGE_EDGE),
        Some(v) if (u64::from(MIN_IMAGE_EDGE)..=u64::from(MAX_IMAGE_EDGE)).contains(&v) => {
            Ok(v as u32)
        }
        Some(_) => Err(Error::invalid(format!(
            "max_edge must be between {MIN_IMAGE_EDGE} and {MAX_IMAGE_EDGE}"
        ))),
    }
}

/// Area-average downscale of compact 4-byte pixels (any channel order). Returns the input
/// unchanged when no reduction is needed.
pub fn downscale_4ch(
    pixels: &[u8],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| Error::new(ErrorCode::ResourceExhausted, "Image buffer overflow"))?;
    if pixels.len() != expected {
        return Err(Error::new(
            ErrorCode::BackendFailed,
            "Image buffer length does not match its dimensions",
        ));
    }
    if target_width == 0 || target_height == 0 || target_width > width || target_height > height {
        return Err(Error::invalid(
            "Downscale target must be smaller than the source",
        ));
    }
    if target_width == width && target_height == height {
        return Ok(pixels.to_vec());
    }
    let mut out = vec![0u8; target_width as usize * target_height as usize * 4];
    let stride = width as usize * 4;
    for ty in 0..target_height as usize {
        let y0 = ty * height as usize / target_height as usize;
        let y1 = (((ty + 1) * height as usize).div_ceil(target_height as usize)).max(y0 + 1);
        for tx in 0..target_width as usize {
            let x0 = tx * width as usize / target_width as usize;
            let x1 = (((tx + 1) * width as usize).div_ceil(target_width as usize)).max(x0 + 1);
            let mut sum = [0u32; 4];
            for row in pixels[y0 * stride..y1 * stride].chunks_exact(stride) {
                for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    for c in 0..4 {
                        sum[c] += u32::from(px[c]);
                    }
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (ty * target_width as usize + tx) * 4;
            for c in 0..4 {
                out[o + c] = ((sum[c] + count / 2) / count) as u8;
            }
        }
    }
    Ok(out)
}

/// Resolve a window-relative point to a virtual-desktop point, requiring it to stay inside both
/// the window frame and the virtual desktop.
pub fn window_point_to_screen(frame: Rect, desktop: Rect, x: i32, y: i32) -> Result<(i32, i32)> {
    if x < 0 || y < 0 || x >= frame.width || y >= frame.height {
        return Err(Error::invalid(
            "Point lies outside the target window; take a fresh capture",
        ));
    }
    let sx = frame
        .x
        .checked_add(x)
        .ok_or_else(|| Error::invalid("Point overflows the virtual desktop"))?;
    let sy = frame
        .y
        .checked_add(y)
        .ok_or_else(|| Error::invalid("Point overflows the virtual desktop"))?;
    if !desktop.contains(sx, sy) {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Point is off screen; move the window fully onto a monitor first",
        ));
    }
    Ok((sx, sy))
}

/// Intermediate points for a drag, excluding the start and including the end.
pub fn drag_path(from: (i32, i32), to: (i32, i32), steps: u32) -> Vec<(i32, i32)> {
    let steps = steps.max(1);
    (1..=steps)
        .map(|i| {
            let t = f64::from(i) / f64::from(steps);
            (
                (f64::from(from.0) + f64::from(to.0 - from.0) * t).round() as i32,
                (f64::from(from.1) + f64::from(to.1 - from.1) * t).round() as i32,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_rejects_empty_and_checks_containment() {
        assert!(Rect::from_edges(10, 10, 10, 20).is_err());
        let r = Rect::from_edges(-1920, 0, 0, 1080).unwrap();
        assert!(r.contains(-1920, 0));
        assert!(r.contains(-1, 1079));
        assert!(!r.contains(0, 0));
    }

    #[test]
    fn fit_within_preserves_aspect_and_never_upscales() {
        assert_eq!(fit_within(800, 600, 1568), (800, 600));
        assert_eq!(fit_within(3840, 2160, 1568), (1568, 882));
        assert_eq!(fit_within(1000, 4000, 1000), (250, 1000));
    }

    #[test]
    fn image_edge_bounds() {
        assert_eq!(image_edge(None).unwrap(), DEFAULT_IMAGE_EDGE);
        assert_eq!(image_edge(Some(256)).unwrap(), 256);
        assert!(image_edge(Some(255)).is_err());
        assert!(image_edge(Some(4097)).is_err());
    }

    #[test]
    fn capture_mapping_round_trips_unscaled_and_scaled_points() {
        let same = CaptureMapping {
            window_width: 1000,
            window_height: 500,
            image_width: 1000,
            image_height: 500,
        };
        assert_eq!(same.image_to_window(10.0, 20.0).unwrap(), (10, 20));
        assert_eq!(same.image_to_window(999.0, 499.0).unwrap(), (999, 499));
        let half = CaptureMapping {
            window_width: 3000,
            window_height: 2000,
            image_width: 1500,
            image_height: 1000,
        };
        assert!((half.image_scale() - 0.5).abs() < 1e-9);
        assert_eq!(half.image_to_window(100.0, 50.0).unwrap(), (201, 101));
        assert_eq!(half.image_to_window(1499.0, 999.0).unwrap(), (2999, 1999));
        assert!(half.image_to_window(1500.0, 0.0).is_err());
        assert!(half.image_to_window(-1.0, 0.0).is_err());
        assert!(half.image_to_window(f64::NAN, 0.0).is_err());
    }

    #[test]
    fn window_points_map_across_monitors_and_stay_inside() {
        let desktop = Rect::from_edges(-2560, -200, 1920, 1080).unwrap();
        let frame = Rect {
            x: -2000,
            y: 100,
            width: 800,
            height: 600,
        };
        assert_eq!(
            window_point_to_screen(frame, desktop, 10, 20).unwrap(),
            (-1990, 120)
        );
        assert!(window_point_to_screen(frame, desktop, 800, 0).is_err());
        assert!(window_point_to_screen(frame, desktop, -1, 0).is_err());
        let off = Rect {
            x: 1800,
            y: 0,
            width: 400,
            height: 300,
        };
        assert_eq!(
            window_point_to_screen(off, desktop, 300, 10)
                .unwrap_err()
                .code,
            ErrorCode::PolicyDenied
        );
    }

    #[test]
    fn downscale_averages_blocks() {
        // 2x2 -> 1x1: average of four pixels.
        let px = [
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255,
        ];
        assert_eq!(
            downscale_4ch(&px, 2, 2, 1, 1).unwrap(),
            vec![128, 128, 128, 255]
        );
        assert_eq!(downscale_4ch(&px, 2, 2, 2, 2).unwrap(), px.to_vec());
        assert!(downscale_4ch(&px, 2, 2, 3, 1).is_err());
        assert!(downscale_4ch(&px[..12], 2, 2, 1, 1).is_err());
        // Non-integer ratio keeps every output pixel defined.
        let big = vec![200u8; 7 * 5 * 4];
        let small = downscale_4ch(&big, 7, 5, 3, 2).unwrap();
        assert_eq!(small.len(), 3 * 2 * 4);
        assert!(small.iter().all(|v| *v == 200));
    }

    #[test]
    fn drag_path_ends_at_target() {
        let path = drag_path((0, 0), (100, -50), 4);
        assert_eq!(path.len(), 4);
        assert_eq!(path[0], (25, -13));
        assert_eq!(*path.last().unwrap(), (100, -50));
        assert_eq!(drag_path((5, 5), (5, 5), 0), vec![(5, 5)]);
    }
}
