//! Built-in Windows text recognition (Windows.Media.Ocr).
//!
//! Recognition runs on a dedicated multithreaded WinRT apartment thread so no WinRT object
//! crosses into Tokio. The engine uses the user's installed OCR language packs; it reports no
//! confidence, so callers mark Windows results as estimated.
use semwright_screen_text::{
    Engine, Line, Recognition, Rect, Word,
    raster::{Raster, flatten_background, normalize_polarity, recognition_scale},
};
use semwright_types::{Error, ErrorCode, Result};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::{OcrEngine, OcrResult},
    Storage::Streams::DataWriter,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::HSTRING,
};

/// Pixel budget handed to the engine after scaling.
const MAX_SCALED_PIXELS: u64 = 16_777_216;

struct Mta;

impl Mta {
    fn enter() -> Result<Self> {
        // SAFETY: called on a thread created by `on_mta_thread`; balanced in Drop.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| {
            Error::new(
                ErrorCode::Unavailable,
                "Windows text recognition apartment initialization failed",
            )
        })?;
        Ok(Self)
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        // SAFETY: balances the successful RoInitialize on this same thread.
        unsafe { RoUninitialize() };
    }
}

fn on_mta_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    std::thread::Builder::new()
        .name("semwright-ocr".into())
        .spawn(move || {
            let _apartment = Mta::enter()?;
            work()
        })
        .map_err(|_| {
            Error::new(
                ErrorCode::Unavailable,
                "Text recognition thread unavailable",
            )
        })?
        .join()
        .map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Text recognition thread stopped unexpectedly",
            )
        })?
}

fn failed(message: &'static str) -> impl Fn(windows::core::Error) -> Error {
    move |_| Error::new(ErrorCode::BackendFailed, message)
}

/// True when at least one OCR language pack is installed for this user.
pub fn ocr_supported() -> bool {
    on_mta_thread(|| {
        Ok(OcrEngine::AvailableRecognizerLanguages()
            .and_then(|l| l.Size())
            .is_ok_and(|n| n > 0))
    })
    .unwrap_or(false)
}

fn engine_for(languages: &[String]) -> Result<OcrEngine> {
    for tag in languages {
        let Ok(language) = Language::CreateLanguage(&HSTRING::from(tag.as_str())) else {
            continue;
        };
        if OcrEngine::IsLanguageSupported(&language).unwrap_or(false)
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language)
        {
            return Ok(engine);
        }
    }
    if !languages.is_empty() {
        return Err(Error::unavailable(
            "None of the requested languages has a Windows OCR language pack installed; add one in Settings > Time & language > Language",
        ));
    }
    OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
        Error::unavailable(
            "No Windows OCR language pack is installed for the user's languages; add one in Settings > Time & language > Language",
        )
    })
}

fn rect(r: windows::Foundation::Rect) -> Rect {
    Rect::new(r.X as f64, r.Y as f64, r.Width as f64, r.Height as f64)
}

fn collect(result: &OcrResult, width: u32, height: u32) -> windows::core::Result<Recognition> {
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            words.push(Word {
                text: word.Text()?.to_string(),
                bounds: rect(word.BoundingRect()?),
                confidence: None,
            });
        }
        let Some(bounds) = Rect::union(words.iter().map(|w| &w.bounds)) else {
            continue;
        };
        lines.push(Line {
            text: line.Text()?.to_string(),
            bounds,
            confidence: None,
            words,
        });
    }
    Ok(Recognition {
        engine: Engine::WindowsMediaOcr,
        width,
        height,
        lines,
    })
}

/// Recognizes text in `raster`. Boxes are returned in the raster's own pixels.
///
/// Two passes over the same pixels: the polarity-normalized image, then a flattened,
/// high-contrast copy that only adds words the first pass missed. Windows.Media.Ocr drops
/// dim text on dark themes (light-gray values in Blender fields, timeline numbers) that the
/// second image turns into black on white. The result depends only on the image and the
/// languages.
pub fn recognize(raster: &Raster, languages: &[String]) -> Result<Recognition> {
    let raster = raster.clone();
    let languages = languages.to_vec();
    on_mta_thread(move || {
        let engine = engine_for(&languages)?;
        let max_side =
            OcrEngine::MaxImageDimension().map_err(failed("Windows OCR limits are unavailable"))?;
        let scale = recognition_scale(raster.width, raster.height, max_side, MAX_SCALED_PIXELS);
        let first = recognize_prepared(&engine, &resize(normalize_polarity(&raster), scale))?
            .unscale(scale, raster.width, raster.height);
        // The second pass is an improvement, never a requirement.
        Ok(
            match recognize_prepared(&engine, &resize(flatten_background(&raster), scale)) {
                Ok(second) => {
                    first.merge_missing(second.unscale(scale, raster.width, raster.height))
                }
                Err(_) => first,
            },
        )
    })
}

fn resize(raster: Raster, scale: f64) -> Raster {
    if scale == 1.0 {
        raster
    } else {
        raster.scaled(scale)
    }
}

/// One recognition of an already prepared image, in that image's pixels.
fn recognize_prepared(engine: &OcrEngine, prepared: &Raster) -> Result<Recognition> {
    // Gray BGRA: recognition does not need color and this keeps one input format.
    let mut bgra = Vec::with_capacity(prepared.luma.len() * 4);
    for v in &prepared.luma {
        bgra.extend_from_slice(&[*v, *v, *v, 255]);
    }
    let writer = DataWriter::new().map_err(failed("Windows OCR buffer unavailable"))?;
    writer
        .WriteBytes(&bgra)
        .map_err(failed("Windows OCR buffer write failed"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(failed("Windows OCR buffer unavailable"))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        prepared.width as i32,
        prepared.height as i32,
    )
    .map_err(failed("Windows OCR bitmap creation failed"))?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|operation| operation.join())
        .map_err(failed("Windows text recognition failed"))?;
    collect(&result, prepared.width, prepared.height)
        .map_err(failed("Windows text recognition result was unreadable"))
}
