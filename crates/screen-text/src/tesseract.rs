//! Tesseract (command-line) recognizer, used on Linux where the OS has no built-in OCR.
//!
//! The image is passed on stdin and TSV is read from stdout; no file is written. Tesseract is
//! an optional system package (`tesseract-ocr` on Debian/Ubuntu/Fedora, `tesseract` on Arch).
use crate::{
    Engine, Line, Recognition, Rect, Word,
    raster::{Raster, normalize_polarity, recognition_scale},
};
use semwright_types::{Error, ErrorCode, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_TSV_BYTES: usize = 8 * 1024 * 1024;
const SCALED_MAX_SIDE: u32 = 8192;
const SCALED_MAX_PIXELS: u64 = 16_777_216;
/// Words Tesseract itself scores this low are noise (box borders, icons).
const NOISE_CONFIDENCE: f64 = 0.3;

/// Absolute path of the `tesseract` executable on `PATH`, if installed.
pub fn executable() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("tesseract"))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Maps BCP-47 tags to Tesseract traineddata names.
pub fn tesseract_language(tag: &str) -> Option<&'static str> {
    let lower = tag.to_ascii_lowercase();
    let primary = lower.split('-').next().unwrap_or_default();
    Some(match primary {
        "en" => "eng",
        "es" => "spa",
        "fr" => "fra",
        "de" => "deu",
        "it" => "ita",
        "pt" => "por",
        "nl" => "nld",
        "pl" => "pol",
        "sv" => "swe",
        "da" => "dan",
        "nb" | "no" => "nor",
        "fi" => "fin",
        "cs" => "ces",
        "tr" => "tur",
        "ru" => "rus",
        "uk" => "ukr",
        "el" => "ell",
        "ja" => "jpn",
        "ko" => "kor",
        "ar" => "ara",
        "he" => "heb",
        "hi" => "hin",
        "vi" => "vie",
        "zh" if lower.contains("hant") || lower.ends_with("-tw") || lower.ends_with("-hk") => {
            "chi_tra"
        }
        "zh" => "chi_sim",
        _ => return None,
    })
}

/// Parses Tesseract TSV (`level page block par line word left top width height conf text`).
/// Boxes are divided by `scale` to return to the caller's pixels.
pub fn parse_tsv(tsv: &str, scale: f64) -> Vec<Line> {
    let mut lines: BTreeMap<(u32, u32, u32, u32), Vec<Word>> = BTreeMap::new();
    let mut order: Vec<(u32, u32, u32, u32)> = Vec::new();
    for row in tsv.lines().skip(1) {
        let cols: Vec<&str> = row.splitn(12, '\t').collect();
        if cols.len() != 12 || cols[0] != "5" {
            continue;
        }
        let nums: Option<Vec<f64>> = cols[1..11].iter().map(|c| c.trim().parse().ok()).collect();
        let Some(n) = nums else { continue };
        let text = cols[11].trim();
        let confidence = (n[9] / 100.0).clamp(0.0, 1.0);
        if text.is_empty() || n[9] < 0.0 {
            continue;
        }
        if confidence < NOISE_CONFIDENCE || !text.chars().any(char::is_alphanumeric) {
            continue;
        }
        let bounds = Rect::new(n[5], n[6], n[7], n[8]).unscale(scale);
        if !bounds.is_valid() {
            continue;
        }
        let key = (n[0] as u32, n[1] as u32, n[2] as u32, n[3] as u32);
        let entry = lines.entry(key).or_default();
        if entry.is_empty() {
            order.push(key);
        }
        entry.push(Word {
            text: text.to_owned(),
            bounds,
            confidence: Some(confidence),
        });
    }
    order
        .into_iter()
        .filter_map(|key| {
            let words = lines.remove(&key)?;
            let bounds = Rect::union(words.iter().map(|w| &w.bounds))?;
            let text = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let confidence = words
                .iter()
                .filter_map(|w| w.confidence)
                .fold(1.0_f64, f64::min);
            Some(Line {
                text,
                bounds,
                confidence: Some(confidence),
                words,
            })
        })
        .collect()
}

/// Recognizes text in `raster` with the Tesseract executable at `program`.
pub async fn recognize(
    program: &Path,
    raster: &Raster,
    languages: &[String],
    timeout: Duration,
) -> Result<Recognition> {
    let mut codes = Vec::new();
    for tag in languages {
        let code = tesseract_language(tag)
            .ok_or_else(|| Error::invalid(format!("Language {tag} has no Tesseract mapping")))?;
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    let scale = recognition_scale(
        raster.width,
        raster.height,
        SCALED_MAX_SIDE,
        SCALED_MAX_PIXELS,
    );
    let prepared = normalize_polarity(raster);
    let prepared = if scale == 1.0 {
        prepared
    } else {
        prepared.scaled(scale)
    };
    let input = prepared.to_png()?;
    let mut command = tokio::process::Command::new(program);
    command
        .args([
            "stdin",
            "stdout",
            "--psm",
            "11",
            "-c",
            "thresholding_method=2",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("OMP_THREAD_LIMIT", "2")
        .kill_on_drop(true);
    if !codes.is_empty() {
        command.args(["-l", &codes.join("+")]);
    }
    command.arg("tsv");
    let mut child = command.spawn().map_err(|_| {
        Error::unavailable("Tesseract could not be started; install the tesseract-ocr package")
    })?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let run = async {
        let write = async move {
            let result = stdin.write_all(&input).await;
            drop(stdin);
            result
        };
        let read = async {
            let mut out = Vec::new();
            (&mut stdout)
                .take(MAX_TSV_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .await
                .map(|_| out)
        };
        let (written, read) = tokio::join!(write, read);
        let status = child.wait().await;
        (written, read, status)
    };
    let (written, read, status) = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| Error::new(ErrorCode::Timeout, "Text recognition timed out"))?;
    let failed = || {
        Error::new(
            ErrorCode::BackendFailed,
            "Tesseract failed; check that the requested language data is installed",
        )
    };
    written.map_err(|_| failed())?;
    let out = read.map_err(|_| failed())?;
    if !status.map_err(|_| failed())?.success() {
        return Err(failed());
    }
    if out.len() > MAX_TSV_BYTES {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Text recognition output exceeds its budget",
        ));
    }
    let tsv = String::from_utf8_lossy(&out);
    Ok(Recognition {
        engine: Engine::Tesseract,
        width: raster.width,
        height: raster.height,
        lines: parse_tsv(&tsv, scale),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
1\t1\t0\t0\t0\t0\t0\t0\t1280\t520\t-1\t
5\t1\t6\t1\t1\t1\t634\t418\t56\t19\t96.55\tSave
5\t1\t6\t1\t1\t2\t700\t422\t25\t14\t96.78\tas
5\t1\t7\t1\t1\t1\t812\t418\t73\t23\t96.58\tExport
5\t1\t9\t1\t1\t1\t780\t432\t20\t20\t0.0\tm
5\t1\t10\t1\t1\t1\t896\t432\t20\t20\t61.7\t>]
";

    #[test]
    fn tsv_words_are_grouped_by_line_and_scaled_back() {
        let lines = parse_tsv(TSV, 2.0);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Save as");
        assert_eq!(lines[0].words[0].bounds, Rect::new(317.0, 209.0, 28.0, 9.5));
        assert_eq!(lines[1].text, "Export");
        assert!((lines[1].confidence.unwrap() - 0.9658).abs() < 1e-9);
    }

    #[test]
    fn languages_map_to_traineddata_names() {
        assert_eq!(tesseract_language("en-US"), Some("eng"));
        assert_eq!(tesseract_language("es-MX"), Some("spa"));
        assert_eq!(tesseract_language("zh-Hant"), Some("chi_tra"));
        assert_eq!(tesseract_language("zh-CN"), Some("chi_sim"));
        assert_eq!(tesseract_language("tlh"), None);
    }
}
