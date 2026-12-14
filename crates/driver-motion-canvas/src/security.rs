//! Pure input boundaries shared by the driver, compiler and fuzz targets.
use crate::{Error, Result, model::*};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Canonicalize a path and keep the ordinary Win32 spelling on Windows.
///
/// `std::fs::canonicalize` returns a `\\?\C:\...` verbatim path on Windows, while
/// Host-materialized grant roots use the plain absolute spelling. Equality and
/// containment checks must compare like with like, so disk paths are returned
/// as `C:\...`; UNC and device paths keep their verbatim prefix and therefore
/// never match a plain root.
///
/// Inside the Windows AppContainer the DOS-volume form of the final path is not
/// available, because resolving it asks the mount manager, which the sandbox
/// does not grant. The Windows branch therefore resolves the volume-relative
/// final path from an open handle, joins it to the drive the caller named, and
/// accepts the result only when it opens the very same file (volume serial
/// number and file index). A link that leaves the named drive fails closed.
pub fn canonical_path(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    #[cfg(windows)]
    {
        windows_paths::canonical_path(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::canonicalize(path)
    }
}

#[cfg(windows)]
mod windows_paths {
    use std::{
        fs::{File, OpenOptions},
        io,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::{Path, PathBuf},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, GetFinalPathNameByHandleW, VOLUME_NAME_NONE,
    };

    const MAX_FINAL_PATH: usize = 32_768;

    pub(super) fn canonical_path(path: &Path) -> io::Result<PathBuf> {
        let absolute = std::path::absolute(path)?;
        let Some(text) = absolute.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Windows path is not valid Unicode",
            ));
        };
        let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
        let bytes = plain.as_bytes();
        let drive_path = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        if !drive_path {
            // UNC and device paths keep the standard verbatim spelling.
            return std::fs::canonicalize(path);
        }
        let file = open_for_identity(&absolute)?;
        let tail = final_path_without_volume(&file)?;
        let drive = plain[..2].to_ascii_uppercase();
        let candidate = PathBuf::from(format!("{drive}{tail}"));
        let reopened = open_for_identity(&candidate)?;
        if identity(&file)? != identity(&reopened)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Windows path resolves outside the named drive",
            ));
        }
        Ok(candidate)
    }

    fn open_for_identity(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    fn final_path_without_volume(file: &File) -> io::Result<String> {
        let mut buffer = vec![0u16; MAX_FINAL_PATH];
        // SAFETY: `file` owns a live handle for the whole call and `buffer` is a
        // writable allocation of exactly the length passed.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_NONE,
            )
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length >= buffer.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows final path is oversized",
            ));
        }
        let tail = String::from_utf16(&buffer[..length]).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows final path is not valid UTF-16",
            )
        })?;
        if !tail.starts_with('\\') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows final path is not volume-relative",
            ));
        }
        Ok(tail)
    }

    fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
        // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value of this
        // plain-data structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `file` owns a live handle and `info` is a writable structure of
        // the exact type the call fills.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}
pub fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn relative_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.len() > 512
        || path.split('/').count() > 12
        || path.contains(['\\', ':', '%', '\0'])
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == ".." || s.len() > 128)
    {
        return Err(Error::invalid(
            "Path must be a bounded relative path without traversal or URLs",
        ));
    }
    Ok(())
}
pub fn literal_color(value: &str) -> bool {
    value == "transparent"
        || (matches!(value.len(), 4 | 5 | 7 | 9)
            && value.starts_with('#')
            && value[1..].bytes().all(|b| b.is_ascii_hexdigit()))
}
pub fn font(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}
/// The compiler emits JSON string expressions in external TypeScript modules.
/// No user content is inserted into HTML or a JavaScript template literal.
pub fn js_string(value: &str) -> String {
    serde_json::to_string(value).expect("serializing a string is infallible")
}
/// A deliberately small, non-active SVG geometry subset.
pub fn validate_svg(value: &str) -> Result<()> {
    if value.len() > MAX_SVG {
        return Err(Error::invalid("SVG exceeds bounds"));
    }
    let doc = roxmltree::Document::parse(value).map_err(|_| Error::invalid("Malformed SVG"))?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err(Error::invalid("Expected an SVG root"));
    }
    let mut count = 0;
    let mut ids = BTreeSet::new();
    for node in doc.descendants() {
        if node.is_pi() {
            return Err(Error::invalid(
                "SVG processing instructions are not supported",
            ));
        }
        if !node.is_element() {
            continue;
        }
        count += 1;
        if count > 2048 || node.attributes().len() > 32 {
            return Err(Error::invalid("SVG tree exceeds bounds"));
        }
        if !matches!(
            node.tag_name().name(),
            "svg"
                | "g"
                | "path"
                | "rect"
                | "circle"
                | "ellipse"
                | "line"
                | "polyline"
                | "polygon"
                | "title"
                | "desc"
        ) {
            return Err(Error::invalid("Unsupported SVG element"));
        }
        for attr in node.attributes() {
            if attr.namespace().is_some() {
                return Err(Error::invalid(
                    "Namespaced SVG attributes are not supported",
                ));
            }
            let name = attr.name();
            let v = attr.value();
            if v.len() > 65536 {
                return Err(Error::invalid("SVG attribute exceeds bounds"));
            }
            if !matches!(
                name,
                "id" | "viewBox"
                    | "width"
                    | "height"
                    | "x"
                    | "y"
                    | "x1"
                    | "x2"
                    | "y1"
                    | "y2"
                    | "cx"
                    | "cy"
                    | "r"
                    | "rx"
                    | "ry"
                    | "d"
                    | "points"
                    | "transform"
                    | "fill"
                    | "stroke"
                    | "stroke-width"
                    | "stroke-linecap"
                    | "stroke-linejoin"
                    | "stroke-miterlimit"
                    | "stroke-dasharray"
                    | "stroke-dashoffset"
                    | "fill-rule"
                    | "opacity"
                    | "fill-opacity"
                    | "stroke-opacity"
                    | "preserveAspectRatio"
                    | "version"
            ) {
                return Err(Error::invalid("Unsupported SVG attribute"));
            }
            if name == "id" {
                if !identifier(v) || !ids.insert(v) {
                    return Err(Error::invalid("Invalid SVG id"));
                }
            } else if matches!(name, "fill" | "stroke") {
                if !literal_color(v) && v != "none" && v != "currentColor" {
                    return Err(Error::invalid("SVG paint must be a literal color"));
                }
            } else if !v
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" .,()+-%\t\r\n".contains(&b))
            {
                return Err(Error::invalid("Unsupported SVG attribute value"));
            }
        }
    }
    Ok(())
}
/// Only a fixed vocabulary of mathematical commands reaches the math renderer.
pub fn validate_latex(value: &str) -> Result<()> {
    if value.len() > 8192 {
        return Err(Error::invalid("LaTeX exceeds bounds"));
    }
    let command = regex::Regex::new(r"\\([A-Za-z]+)").expect("constant regex");
    for token in command.captures_iter(value) {
        if !matches!(
            &token[1],
            "frac"
                | "sqrt"
                | "sum"
                | "prod"
                | "int"
                | "lim"
                | "sin"
                | "cos"
                | "tan"
                | "log"
                | "ln"
                | "exp"
                | "alpha"
                | "beta"
                | "gamma"
                | "delta"
                | "theta"
                | "pi"
                | "sigma"
                | "phi"
                | "omega"
                | "Delta"
                | "Theta"
                | "Pi"
                | "Sigma"
                | "Omega"
                | "infty"
                | "cdot"
                | "times"
                | "div"
                | "pm"
                | "leq"
                | "geq"
                | "neq"
                | "approx"
                | "rightarrow"
                | "left"
                | "right"
                | "begin"
                | "end"
                | "mathrm"
                | "mathbf"
                | "mathbb"
                | "operatorname"
                | "text"
                | "quad"
                | "qquad"
                | "overline"
                | "underline"
                | "vec"
                | "hat"
                | "binom"
                | "displaystyle"
        ) {
            return Err(Error::invalid("Unsupported mathematical command"));
        }
    }
    Ok(())
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PngHeaderEvidence {
    pub width: u32,
    pub height: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PngEvidence {
    pub width: u32,
    pub height: u32,
    pub min_alpha: u8,
    pub max_alpha: u8,
    pub pixel_sha256: String,
}
fn validate_png_bounds(width: u32, height: u32, animated: bool) -> Result<()> {
    if width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || u64::from(width) * u64::from(height) > 8_847_360
        || animated
    {
        return Err(Error::invalid("PNG dimensions or animation exceed limits"));
    }
    Ok(())
}
pub fn inspect_png_header(bytes: &[u8]) -> Result<PngHeaderEvidence> {
    if bytes.len() > MAX_ASSET_BYTES {
        return Err(Error::invalid("PNG exceeds byte limit"));
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 67_108_864 });
    let reader = decoder
        .read_info()
        .map_err(|_| Error::invalid("Invalid PNG header"))?;
    let info = reader.info();
    validate_png_bounds(info.width, info.height, info.animation_control.is_some())?;
    Ok(PngHeaderEvidence {
        width: info.width,
        height: info.height,
    })
}
pub fn inspect_png(bytes: &[u8]) -> Result<PngEvidence> {
    if bytes.len() > MAX_ASSET_BYTES {
        return Err(Error::invalid("PNG exceeds byte limit"));
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 67_108_864 });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|_| Error::invalid("Invalid PNG header"))?;
    let info = reader.info();
    validate_png_bounds(info.width, info.height, info.animation_control.is_some())?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| Error::invalid("PNG buffer overflow"))?;
    if size > 67_108_864 {
        return Err(Error::invalid("PNG decode allocation exceeds limit"));
    }
    let mut buffer = vec![0; size];
    let output = reader
        .next_frame(&mut buffer)
        .map_err(|_| Error::invalid("Invalid PNG frame or checksum"))?;
    let buffer = &buffer[..output.buffer_size()];
    let mut hash = Sha256::new();
    let mut min_alpha = 255;
    let mut max_alpha = 0;
    let stride = match output.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return Err(Error::invalid("Unexpanded PNG pixels")),
    };
    if stride == 4 {
        // Decoded RGBA already has the canonical byte order. Hash it as one
        // slice; millions of four-byte updates delay terminal job observation.
        hash.update(buffer);
        for &alpha in buffer.iter().skip(3).step_by(4) {
            min_alpha = min_alpha.min(alpha);
            max_alpha = max_alpha.max(alpha);
        }
    } else {
        for pixel in buffer.chunks_exact(stride) {
            let rgba = match stride {
                1 => [pixel[0], pixel[0], pixel[0], 255],
                2 => [pixel[0], pixel[0], pixel[0], pixel[1]],
                3 => [pixel[0], pixel[1], pixel[2], 255],
                _ => unreachable!("RGBA is handled without conversion"),
            };
            min_alpha = min_alpha.min(rgba[3]);
            max_alpha = max_alpha.max(rgba[3]);
            hash.update(rgba);
        }
    }
    Ok(PngEvidence {
        width: output.width,
        height: output.height,
        min_alpha,
        max_alpha,
        pixel_sha256: hex::encode(hash.finalize()),
    })
}

/// Validates actual context attributes captured by the fixed native exporter.
/// This data does not confer provider/Host authority; the manifest receipt does.
pub fn validate_canvas_color_evidence(
    value: &serde_json::Value,
    width: u32,
    height: u32,
    expected_space: &str,
) -> Result<()> {
    use serde_json::Value;
    let Some(object) = value.as_object() else {
        return Err(Error::invalid(
            "Native canvas color observation must be an object",
        ));
    };
    let fields = ["api", "color_space", "alpha", "width", "height"];
    if object.len() != fields.len()
        || fields.iter().any(|key| !object.contains_key(*key))
        || !matches!(expected_space, "srgb" | "display-p3")
        || value.get("api").and_then(Value::as_str)
            != Some("CanvasRenderingContext2D.getContextAttributes")
        || value.get("color_space").and_then(Value::as_str) != Some(expected_space)
        || value.get("alpha").and_then(Value::as_bool).is_none()
        || value.get("width").and_then(Value::as_u64) != Some(u64::from(width))
        || value.get("height").and_then(Value::as_u64) != Some(u64::from(height))
    {
        return Err(Error::invalid(
            "Native canvas color attributes differ or are unknown",
        ));
    }
    // Context alpha capability is observed, not equated with pixel opacity.
    // Full PNG decoding establishes the actual alpha of the exported pixels.
    Ok(())
}

#[cfg(test)]
mod canvas_color_tests {
    use super::*;
    use serde_json::json;
    fn observed() -> serde_json::Value {
        json!({"api":"CanvasRenderingContext2D.getContextAttributes","color_space":"srgb",
            "alpha":true,"width":1920,"height":1080})
    }
    #[test]
    fn observed_canvas_color_accepts_real_context_alpha_capability() {
        assert!(validate_canvas_color_evidence(&observed(), 1920, 1080, "srgb").is_ok());
        let mut p3 = observed();
        p3["color_space"] = json!("display-p3");
        assert!(validate_canvas_color_evidence(&p3, 1920, 1080, "display-p3").is_ok());
        assert!(validate_canvas_color_evidence(&p3, 1920, 1080, "srgb").is_err());
    }
    #[test]
    fn observed_canvas_color_refuses_missing_config_substitutes_and_wrong_types() {
        for v in [
            json!(null),
            json!({}),
            json!({"color_space":"srgb","alpha":false}),
            json!({"api":"requested-profile","color_space":"srgb","alpha":false,"width":1920,"height":1080}),
        ] {
            assert!(validate_canvas_color_evidence(&v, 1920, 1080, "srgb").is_err());
        }
        for (field, bad) in [
            ("alpha", json!(null)),
            ("width", json!("1920")),
            ("height", json!(1079)),
            ("color_space", json!("unknown")),
            ("api", json!(null)),
        ] {
            let mut v = observed();
            v[field] = bad;
            assert!(validate_canvas_color_evidence(&v, 1920, 1080, "srgb").is_err());
        }
        let mut v = observed();
        v["extra"] = json!(1);
        assert!(validate_canvas_color_evidence(&v, 1920, 1080, "srgb").is_err());
    }
}

#[cfg(test)]
mod png_digest_regressions {
    use super::*;
    use sha2::Digest;
    fn png_data(color: png::ColorType, depth: png::BitDepth, pixels: &[u8], width: u32) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut output, width, 1);
            encoder.set_color(color);
            encoder.set_depth(depth);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(pixels)
                .unwrap();
        }
        output
    }
    fn check(data: &[u8], rgba: &[u8], min: u8, max: u8) {
        let b = inspect_png(data).unwrap();
        let expected = hex::encode(sha2::Sha256::digest(rgba));
        assert_eq!(b.pixel_sha256, expected);
        assert_eq!((b.min_alpha, b.max_alpha), (min, max));
    }
    #[test]
    fn rgba_mixed_alpha_keeps_canonical_bytes() {
        let pixels = [1, 2, 3, 0, 4, 5, 6, 127, 7, 8, 9, 255];
        check(
            &png_data(png::ColorType::Rgba, png::BitDepth::Eight, &pixels, 3),
            &pixels,
            0,
            255,
        );
    }
    #[test]
    fn rgb_keeps_opaque_rgba_expansion() {
        check(
            &png_data(
                png::ColorType::Rgb,
                png::BitDepth::Eight,
                &[3, 4, 5, 6, 7, 8],
                2,
            ),
            &[3, 4, 5, 255, 6, 7, 8, 255],
            255,
            255,
        );
    }
    #[test]
    fn grayscale_keeps_rgb_replication() {
        check(
            &png_data(png::ColorType::Grayscale, png::BitDepth::Eight, &[0, 70], 2),
            &[0, 0, 0, 255, 70, 70, 70, 255],
            255,
            255,
        );
    }
    #[test]
    fn grayscale_alpha_keeps_transparency() {
        check(
            &png_data(
                png::ColorType::GrayscaleAlpha,
                png::BitDepth::Eight,
                &[40, 9, 120, 230],
                2,
            ),
            &[40, 40, 40, 9, 120, 120, 120, 230],
            9,
            230,
        );
    }
    #[test]
    fn rgba_sixteen_bit_retains_existing_strip_transform() {
        check(
            &png_data(
                png::ColorType::Rgba,
                png::BitDepth::Sixteen,
                &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0],
                1,
            ),
            &[0x12, 0x56, 0x9a, 0xde],
            0xde,
            0xde,
        );
    }
    #[test]
    fn indexed_transparency_is_expanded_before_digest() {
        let mut data = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut data, 2, 1);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(vec![10, 20, 30, 40, 50, 60]);
            encoder.set_trns(vec![0, 128]);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0, 1])
                .unwrap();
        }
        check(&data, &[10, 20, 30, 0, 40, 50, 60, 128], 0, 128);
    }
    #[test]
    fn corrupted_compressed_pixels_still_fail() {
        let mut data = png_data(png::ColorType::Rgba, png::BitDepth::Eight, &[1, 2, 3, 4], 1);
        let offset = data.windows(4).position(|v| v == b"IDAT").unwrap() + 4;
        data[offset] ^= 0x80;
        assert!(inspect_png(&data).is_err());
    }
    #[test]
    fn excessive_width_still_fails_before_decode() {
        let data = png_data(
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            &vec![255; 4097 * 4],
            4097,
        );
        assert!(inspect_png(&data).is_err());
    }
}
