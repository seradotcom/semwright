//! Minimal grayscale raster used for box detection and recognizer input preparation.
use semwright_types::{Error, ErrorCode, Result};
use std::io::Read;
use std::path::Path;

/// Same pixel budget as the largest capture backend: each side at most 4096, and up to a
/// 4096x2160 window (a maximized window on a 4K monitor).
pub const MAX_SIDE: u32 = 4096;
pub const MAX_PIXELS: u64 = 4096 * 2160;
/// Largest PNG accepted from a capture artifact.
pub const MAX_PNG_BYTES: u64 = 8 * 1024 * 1024;

/// 8-bit luma image, row-major, no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub luma: Vec<u8>,
}

fn check_size(width: u32, height: u32, max_side: u32, max_pixels: u64) -> Result<usize> {
    if width == 0 || height == 0 {
        return Err(Error::invalid("Image has no pixels"));
    }
    if width > max_side || height > max_side || width as u64 * height as u64 > max_pixels {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Image exceeds the recognition pixel budget",
        ));
    }
    Ok(width as usize * height as usize)
}

fn luma(r: u8, g: u8, b: u8) -> u8 {
    // ITU-R BT.601 integer approximation.
    ((r as u32 * 299 + g as u32 * 587 + b as u32 * 114 + 500) / 1000) as u8
}

impl Raster {
    pub fn new(width: u32, height: u32, luma: Vec<u8>) -> Result<Self> {
        let n = check_size(width, height, MAX_SIDE, MAX_PIXELS)?;
        if luma.len() != n {
            return Err(Error::invalid("Raster buffer does not match its size"));
        }
        Ok(Self {
            width,
            height,
            luma,
        })
    }

    /// From compact BGRA8 rows, as produced by Windows.Graphics.Capture.
    pub fn from_bgra(width: u32, height: u32, bgra: &[u8]) -> Result<Self> {
        let n = check_size(width, height, MAX_SIDE, MAX_PIXELS)?;
        if bgra.len() != n * 4 {
            return Err(Error::invalid("BGRA buffer does not match its size"));
        }
        let luma = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| luma(p[2], p[1], p[0]))
            .collect();
        Ok(Self {
            width,
            height,
            luma,
        })
    }

    /// Decodes a PNG (any 8/16-bit gray, gray-alpha, RGB, RGBA or palette image).
    pub fn from_png(bytes: &[u8]) -> Result<Self> {
        let bad = || Error::invalid("Capture is not a readable PNG image");
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(|_| bad())?;
        let info = reader.info();
        check_size(info.width, info.height, MAX_SIDE, MAX_PIXELS)?;
        let size = reader.output_buffer_size().ok_or_else(bad)?;
        let mut buffer = vec![0; size];
        let frame = reader.next_frame(&mut buffer).map_err(|_| bad())?;
        let data = &buffer[..frame.buffer_size()];
        let channels = match frame.color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Indexed => return Err(bad()),
        };
        let (width, height) = (frame.width, frame.height);
        let stride = frame.line_size;
        let mut out = Vec::with_capacity(width as usize * height as usize);
        for row in data.chunks_exact(stride).take(height as usize) {
            for px in row[..width as usize * channels].chunks_exact(channels) {
                out.push(match channels {
                    1 | 2 => px[0],
                    _ => luma(px[0], px[1], px[2]),
                });
            }
        }
        Self::new(width, height, out)
    }

    /// Reads a PNG file with a size bound; never follows the file beyond `MAX_PNG_BYTES`.
    pub fn from_png_file(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)
            .map_err(|_| Error::new(ErrorCode::NotFound, "Capture image is not available"))?;
        let mut bytes = Vec::new();
        file.take(MAX_PNG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::new(ErrorCode::BackendFailed, "Capture image read failed"))?;
        if bytes.len() as u64 > MAX_PNG_BYTES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Capture image exceeds the byte budget",
            ));
        }
        Self::from_png(&bytes)
    }

    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.luma[y as usize * self.width as usize + x as usize]
    }

    /// Bilinear resize by `factor`. Used to enlarge small UI text before recognition.
    pub fn scaled(&self, factor: f64) -> Raster {
        let width = ((self.width as f64 * factor).round() as u32).max(1);
        let height = ((self.height as f64 * factor).round() as u32).max(1);
        let mut luma = Vec::with_capacity(width as usize * height as usize);
        let max_x = (self.width - 1) as f64;
        let max_y = (self.height - 1) as f64;
        for y in 0..height {
            let sy = ((y as f64 + 0.5) / factor - 0.5).clamp(0.0, max_y);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = sy - y0 as f64;
            for x in 0..width {
                let sx = ((x as f64 + 0.5) / factor - 0.5).clamp(0.0, max_x);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = sx - x0 as f64;
                let top = self.get(x0, y0) as f64 * (1.0 - fx) + self.get(x1, y0) as f64 * fx;
                let bottom = self.get(x0, y1) as f64 * (1.0 - fx) + self.get(x1, y1) as f64 * fx;
                luma.push((top * (1.0 - fy) + bottom * fy).round() as u8);
            }
        }
        Raster {
            width,
            height,
            luma,
        }
    }

    /// Encodes as an 8-bit grayscale PNG (recognizer input; never persisted by this crate).
    pub fn to_png(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder
                .write_header()
                .map_err(|_| Error::new(ErrorCode::Internal, "PNG encoding failed"))?;
            writer
                .write_image_data(&self.luma)
                .map_err(|_| Error::new(ErrorCode::Internal, "PNG encoding failed"))?;
        }
        Ok(out)
    }
}

/// Median of the square neighborhood of every pixel (Huang's sliding histogram, one row at a
/// time). Text strokes are thin, so the median is the local background.
fn local_median(raster: &Raster, radius: i64) -> Vec<u8> {
    let (w, h) = (raster.width as i64, raster.height as i64);
    let mut out = vec![0u8; raster.luma.len()];
    for y in 0..h {
        let mut hist = [0u32; 256];
        let mut count = 0u32;
        let rows = (y - radius).max(0)..=(y + radius).min(h - 1);
        let add = |hist: &mut [u32; 256], count: &mut u32, x: i64, delta: i32| {
            if x < 0 || x >= w {
                return;
            }
            for yy in rows.clone() {
                let v = raster.luma[(yy * w + x) as usize] as usize;
                if delta > 0 {
                    hist[v] += 1;
                    *count += 1;
                } else {
                    hist[v] -= 1;
                    *count -= 1;
                }
            }
        };
        for x in -radius..=radius {
            add(&mut hist, &mut count, x, 1);
        }
        for x in 0..w {
            if x > 0 {
                add(&mut hist, &mut count, x - radius - 1, -1);
                add(&mut hist, &mut count, x + radius, 1);
            }
            let half = count / 2;
            let mut seen = 0u32;
            let mut median = 255u8;
            for (value, n) in hist.iter().enumerate() {
                seen += n;
                if seen > half {
                    median = value as u8;
                    break;
                }
            }
            out[(y * w + x) as usize] = median;
        }
    }
    out
}

/// Neighborhood radius for the background estimate: wider than a glyph stroke at UI sizes.
const BACKGROUND_RADIUS: i64 = 10;

/// Flips light-on-dark regions (filled buttons, dark toolbars) to dark-on-light. Recognizers
/// often miss inverted text; the decision uses the local median so glyphs do not flip themselves.
pub fn normalize_polarity(raster: &Raster) -> Raster {
    const DARK: u8 = 110;
    let median = local_median(raster, BACKGROUND_RADIUS);
    let luma = raster
        .luma
        .iter()
        .zip(&median)
        .map(|(v, m)| if *m < DARK { 255 - v } else { *v })
        .collect();
    Raster {
        width: raster.width,
        height: raster.height,
        luma,
    }
}

/// Dark text on a white page, whatever the theme: polarity is normalized, the local background
/// is subtracted and the remaining contrast is amplified. Light-gray values in dark input fields
/// ("0 m" in Blender) and dim labels keep only a small luma step from their background, which
/// recognizers treat as noise; here they end up near black on white. Used for a second
/// recognition pass that only adds words the first pass missed.
pub fn flatten_background(raster: &Raster) -> Raster {
    const GAIN: u32 = 3;
    const NOISE: u32 = 6;
    let normalized = normalize_polarity(raster);
    let background = local_median(&normalized, BACKGROUND_RADIUS);
    let luma = normalized
        .luma
        .iter()
        .zip(&background)
        .map(|(v, bg)| {
            let ink = (*bg as u32).saturating_sub(*v as u32);
            if ink <= NOISE {
                255
            } else {
                255 - (ink * GAIN).min(255) as u8
            }
        })
        .collect();
    Raster {
        width: raster.width,
        height: raster.height,
        luma,
    }
}

/// Factor applied before recognition. Small UI text (9-12 px) is recognized far better at
/// twice its size, so images are doubled when the result stays inside the engine's limits;
/// images already above the limits are reduced.
pub fn recognition_scale(width: u32, height: u32, max_side: u32, max_pixels: u64) -> f64 {
    let side = width.max(height).max(1) as f64;
    let pixels = (width as f64 * height as f64).max(1.0);
    let limit = (max_side as f64 / side).min((max_pixels as f64 / pixels).sqrt());
    if limit >= 2.0 { 2.0 } else { limit.min(1.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattening_turns_dim_text_on_a_dark_field_into_black_on_white() {
        // Dark field (84) with a light-gray glyph column (150), as in Blender's value fields.
        let (w, h) = (60u32, 30u32);
        let mut luma = vec![84u8; (w * h) as usize];
        for y in 10..20 {
            for x in 28..31 {
                luma[(y * w + x) as usize] = 150;
            }
        }
        let flat = flatten_background(&Raster::new(w, h, luma).unwrap());
        assert_eq!(flat.get(5, 5), 255, "background becomes white");
        assert!(
            flat.get(29, 15) < 80,
            "glyph becomes dark: {}",
            flat.get(29, 15)
        );
    }

    #[test]
    fn bgra_and_png_round_trip_to_the_same_luma() {
        let bgra = [
            0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255, 0, 255, 0, 255,
        ];
        let raster = Raster::from_bgra(2, 2, &bgra).unwrap();
        assert_eq!(raster.luma, vec![76, 255, 0, 150]);
        let decoded = Raster::from_png(&raster.to_png().unwrap()).unwrap();
        assert_eq!(decoded, raster);
    }

    #[test]
    fn budgets_are_enforced() {
        assert!(Raster::from_bgra(4097, 1, &vec![0; 4097 * 4]).is_err());
        assert!(Raster::from_bgra(2, 2, &[0; 3]).is_err());
        assert!(Raster::from_png(b"not a png").is_err());
    }

    #[test]
    fn scale_doubles_small_images_and_shrinks_huge_ones() {
        assert_eq!(recognition_scale(800, 600, 4096, 16_777_216), 2.0);
        let shrink = recognition_scale(4000, 3000, 2600, 16_777_216);
        assert!((shrink - 0.65).abs() < 1e-9);
        let raster = Raster::new(2, 1, vec![0, 255]).unwrap();
        let big = raster.scaled(2.0);
        assert_eq!((big.width, big.height), (4, 2));
        assert_eq!(big.luma[0], 0);
        assert_eq!(big.luma[3], 255);
    }

    #[test]
    fn dark_regions_are_flipped_and_light_regions_kept() {
        let mut luma = vec![240u8; 60 * 30];
        for y in 0..30 {
            for x in 30..60 {
                luma[y * 60 + x] = 40;
            }
        }
        let raster = Raster::new(60, 30, luma).unwrap();
        let out = normalize_polarity(&raster);
        assert_eq!(out.get(5, 15), 240);
        assert_eq!(out.get(55, 15), 215);
    }
}
