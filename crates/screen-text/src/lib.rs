//! Text recognized on a screen capture, normalized into named elements.
//!
//! Operating-system text recognition (Windows.Media.Ocr, Apple Vision, Tesseract) returns lines
//! and words with pixel boxes. This crate turns that output into elements an agent can address
//! by name: "text 'Save' at (x, y)". Every element carries a box and a center in the pixels of
//! the capture it came from, plus a confidence value and where that value came from.
//!
//! These elements are inferred from pixels. They are less trustworthy than accessibility
//! elements: the text may be misread, two controls may be merged, and nothing proves that a
//! piece of text is interactive. Callers must prefer `ui.*` elements whenever they exist.
pub mod cache;
pub mod detect;
pub mod raster;
pub mod tesseract;

use detect::find_enclosing_box;
use raster::Raster;
use semwright_types::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Default number of elements returned when the caller does not ask for a bound.
pub const DEFAULT_MAX_ELEMENTS: usize = 200;
/// Hard upper bound on returned elements; keeps responses inside transport frame budgets.
pub const MAX_ELEMENTS: usize = 1000;
const MAX_QUERY_CHARS: usize = 256;
const MAX_LANGUAGES: usize = 4;
const MAX_TEXT_CHARS: usize = 512;

/// Note returned with every result so agents do not over-trust recognized text.
pub const TRUST_NOTE: &str = "Text elements are recognized from pixels. They can be misread or merge neighbouring controls, and nothing proves they are interactive. Prefer accessibility (ui.*) elements when they exist, and verify the effect after acting.";

/// Axis-aligned rectangle in image pixels, origin at the top-left corner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn right(&self) -> f64 {
        self.x + self.width
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
    pub fn is_valid(&self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|v| v.is_finite())
            && self.width > 0.0
            && self.height > 0.0
    }
    /// Smallest rectangle containing every input rectangle.
    pub fn union<'a>(mut rects: impl Iterator<Item = &'a Rect>) -> Option<Rect> {
        let first = *rects.next()?;
        let (mut l, mut t, mut r, mut b) = (first.x, first.y, first.right(), first.bottom());
        for rect in rects {
            l = l.min(rect.x);
            t = t.min(rect.y);
            r = r.max(rect.right());
            b = b.max(rect.bottom());
        }
        Some(Rect::new(l, t, r - l, b - t))
    }
    /// Divides every coordinate; maps boxes found on a resized image back to the original.
    pub fn unscale(&self, factor: f64) -> Rect {
        Rect::new(
            self.x / factor,
            self.y / factor,
            self.width / factor,
            self.height / factor,
        )
    }
    /// Clamps the rectangle to an image; returns `None` when nothing is left.
    pub fn clamp(&self, width: f64, height: f64) -> Option<Rect> {
        let l = self.x.max(0.0);
        let t = self.y.max(0.0);
        let r = self.right().min(width);
        let b = self.bottom().min(height);
        (r > l && b > t).then(|| Rect::new(l, t, r - l, b - t))
    }
    fn json(&self) -> Value {
        json!({
            "x": self.x.round() as i64,
            "y": self.y.round() as i64,
            "width": self.width.round().max(1.0) as i64,
            "height": self.height.round().max(1.0) as i64,
        })
    }
}

/// Which recognizer produced the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    WindowsMediaOcr,
    AppleVision,
    Tesseract,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::WindowsMediaOcr => "windows_media_ocr",
            Self::AppleVision => "apple_vision",
            Self::Tesseract => "tesseract",
        }
    }
}

/// One recognized word. `confidence` is in `0.0..=1.0` when the engine reports one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub bounds: Rect,
    #[serde(default)]
    pub confidence: Option<f64>,
}

/// One recognized line. Engines that only report lines leave `words` empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub text: String,
    pub bounds: Rect,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub words: Vec<Word>,
}

/// Raw recognizer output in the pixels of the image that was recognized.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recognition {
    pub engine: Engine,
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
}

impl Recognition {
    /// Maps a recognition made on an image resized by `factor` back to original pixels.
    pub fn unscale(mut self, factor: f64, width: u32, height: u32) -> Self {
        if factor != 1.0 && factor.is_finite() && factor > 0.0 {
            for line in &mut self.lines {
                line.bounds = line.bounds.unscale(factor);
                for word in &mut line.words {
                    word.bounds = word.bounds.unscale(factor);
                }
            }
        }
        self.width = width;
        self.height = height;
        self
    }
}

impl Recognition {
    /// Adds the lines of a second pass over the same image (for example on
    /// [`raster::flatten_background`]) whose words the first pass did not already cover.
    ///
    /// A word is new when its box overlaps no word of `self` by more than a third of the
    /// smaller box; overlapping words keep the first pass reading. Only whole new words are
    /// added, grouped into new lines, so a reading never mixes the two passes.
    pub fn merge_missing(mut self, other: Recognition) -> Self {
        let overlaps = |a: &Rect, b: &Rect| {
            let w = a.right().min(b.right()) - a.x.max(b.x);
            let h = a.bottom().min(b.bottom()) - a.y.max(b.y);
            if w <= 0.0 || h <= 0.0 {
                return false;
            }
            let smaller = (a.width * a.height).min(b.width * b.height).max(1.0);
            w * h > smaller / 3.0
        };
        let known: Vec<Rect> = self
            .lines
            .iter()
            .flat_map(|l| {
                if l.words.is_empty() {
                    vec![l.bounds]
                } else {
                    l.words.iter().map(|w| w.bounds).collect()
                }
            })
            .collect();
        for line in other.lines {
            let words: Vec<Word> = line
                .words
                .into_iter()
                .filter(|w| {
                    !w.text.trim().is_empty() && !known.iter().any(|k| overlaps(k, &w.bounds))
                })
                .collect();
            let Some(bounds) = Rect::union(words.iter().map(|w| &w.bounds)) else {
                continue;
            };
            let text = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let confidence = words
                .iter()
                .map(|w| w.confidence)
                .try_fold(1.0_f64, |acc, c| c.map(|c| acc.min(c)));
            self.lines.push(Line {
                text,
                bounds,
                confidence,
                words,
            });
        }
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchMode {
    Contains,
    Exact,
}

/// Caller options shared by every backend.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadOptions {
    pub query: Option<String>,
    pub match_mode: MatchMode,
    pub min_confidence: f64,
    pub max_elements: usize,
    pub include_words: bool,
    pub detect_boxes: bool,
    /// BCP-47 language tags, most preferred first. Empty means the engine default.
    pub languages: Vec<String>,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            query: None,
            match_mode: MatchMode::Contains,
            min_confidence: 0.0,
            max_elements: DEFAULT_MAX_ELEMENTS,
            include_words: false,
            detect_boxes: true,
            languages: Vec::new(),
        }
    }
}

impl ReadOptions {
    /// Parses the portable `screen.read_elements` arguments. Unknown keys are rejected by the
    /// command schema before this runs; this re-checks bounds so backends never trust callers.
    pub fn from_args(args: &Value) -> Result<Self> {
        let mut options = Self::default();
        if let Some(query) = args.get("query") {
            let query = query
                .as_str()
                .ok_or_else(|| Error::invalid("query must be a string"))?;
            if query.chars().count() > MAX_QUERY_CHARS {
                return Err(Error::invalid("query exceeds 256 characters"));
            }
            if normalize(query).is_empty() {
                return Err(Error::invalid("query must contain visible text"));
            }
            options.query = Some(query.to_owned());
        }
        if let Some(mode) = args.get("match") {
            options.match_mode = match mode.as_str() {
                Some("contains") => MatchMode::Contains,
                Some("exact") => MatchMode::Exact,
                _ => return Err(Error::invalid("match must be contains or exact")),
            };
        }
        if let Some(value) = args.get("min_confidence") {
            let value = value
                .as_f64()
                .filter(|v| (0.0..=1.0).contains(v))
                .ok_or_else(|| Error::invalid("min_confidence must be between 0 and 1"))?;
            options.min_confidence = value;
        }
        if let Some(value) = args.get("max_elements") {
            let value = value
                .as_u64()
                .filter(|v| (1..=MAX_ELEMENTS as u64).contains(v))
                .ok_or_else(|| Error::invalid("max_elements must be between 1 and 1000"))?;
            options.max_elements = value as usize;
        }
        if let Some(value) = args.get("include_words") {
            options.include_words = value
                .as_bool()
                .ok_or_else(|| Error::invalid("include_words must be a boolean"))?;
        }
        if let Some(value) = args.get("detect_boxes") {
            options.detect_boxes = value
                .as_bool()
                .ok_or_else(|| Error::invalid("detect_boxes must be a boolean"))?;
        }
        if let Some(value) = args.get("languages") {
            let list = value
                .as_array()
                .filter(|l| l.len() <= MAX_LANGUAGES)
                .ok_or_else(|| Error::invalid("languages must list at most 4 tags"))?;
            for tag in list {
                let tag = tag
                    .as_str()
                    .filter(|t| is_language_tag(t))
                    .ok_or_else(|| Error::invalid("languages must be BCP-47 tags such as en-US"))?;
                options.languages.push(tag.to_owned());
            }
        }
        Ok(options)
    }
}

fn is_language_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 35
        && tag.split('-').all(|part| {
            !part.is_empty() && part.len() <= 8 && part.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

/// Lower-cases, collapses whitespace and trims; used for name matching.
pub fn normalize(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Like `normalize`, but also drops surrounding punctuation such as "Save…" or "Name:".
fn normalize_name(text: &str) -> String {
    normalize(text)
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_owned()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Interface glyphs that engines read as stand-alone tokens: disclosure arrows, separators,
/// bullets and check marks. They say nothing about how well the label next to them was read.
const UI_GLYPHS: &str = "<>›»‹«▸▾▶▼◂◀|•·✓✔×✕☐☑";

fn is_ui_glyph(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && t.chars().count() <= 2 && t.chars().all(|c| UI_GLYPHS.contains(c))
}

/// Heuristic stand-in for engines that report no confidence (Windows.Media.Ocr).
///
/// Text that looks like ordinary words scores higher than symbol soup, a run of one repeated
/// letter ("oooooooo", a color palette read as text) or letters and digits shuffled together
/// ("c9v"). It never exceeds 0.85 so an estimated value cannot outrank a strong
/// engine-reported value.
pub fn estimate_confidence(text: &str) -> f64 {
    let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.is_empty() {
        return 0.0;
    }
    if is_ui_glyph(text) {
        return 0.5;
    }
    let plausible = chars
        .iter()
        .filter(|c| c.is_alphanumeric() || ".,:;'\"!?()-&/%+@#$€£…°".contains(**c))
        .count() as f64;
    let ratio = plausible / chars.len() as f64;
    let length = match chars.len() {
        1 => 0.6,
        2 => 0.8,
        _ => 1.0,
    };
    let letters: Vec<char> = chars
        .iter()
        .filter(|c| c.is_alphabetic())
        .flat_map(|c| c.to_lowercase())
        .collect();
    let mut distinct = letters.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let repetition = if letters.len() >= 4 && distinct.len() <= 2 {
        0.35
    } else {
        1.0
    };
    // Letter/digit switches inside one token: "52.1" or "10px" switch at most once, noise
    // such as "c9v" or "t2z4" switches more often.
    let shuffled = text
        .split_whitespace()
        .map(|token| {
            let kinds: Vec<bool> = token
                .chars()
                .filter(|c| c.is_alphanumeric())
                .map(|c| c.is_ascii_digit())
                .collect();
            kinds.windows(2).filter(|w| w[0] != w[1]).count()
        })
        .max()
        .unwrap_or(0);
    let mixing = if shuffled > 1 { 0.6 } else { 1.0 };
    (0.85 * ratio * length * repetition * mixing).clamp(0.0, 0.85)
}

/// Confidence of a run of words. Engine-reported values combine by minimum: one weak word
/// makes the whole label doubtful. Estimated values are a character-weighted mean that leaves
/// out lone interface glyphs ("> Shading" is as good as "Shading"), because the estimate of
/// one short token is too coarse to veto the rest.
fn combined_confidence(words: &[Word]) -> (f64, &'static str) {
    let scored: Vec<(&Word, f64, &'static str)> = words
        .iter()
        .map(|w| {
            let (c, s) = word_confidence(w);
            (w, c, s)
        })
        .collect();
    if scored.iter().all(|(_, _, s)| *s == "engine") {
        let min = scored.iter().map(|(_, c, _)| *c).fold(1.0_f64, f64::min);
        return (if scored.is_empty() { 0.0 } else { min }, "engine");
    }
    let meaningful: Vec<&(&Word, f64, &'static str)> = scored
        .iter()
        .filter(|(w, _, _)| !is_ui_glyph(&w.text))
        .collect();
    let pool: Vec<&(&Word, f64, &'static str)> = if meaningful.is_empty() {
        scored.iter().collect()
    } else {
        meaningful
    };
    let (sum, weight) = pool.iter().fold((0.0, 0.0), |(sum, weight), (w, c, _)| {
        let n = w.text.chars().filter(|c| !c.is_whitespace()).count().max(1) as f64;
        (sum + c * n, weight + n)
    });
    let mean = if weight > 0.0 { sum / weight } else { 0.0 };
    (mean.clamp(0.0, 0.85), "estimated")
}

/// Resolves a capture path returned earlier by this backend's own capture commands.
///
/// Only a plain `<prefix><32 hex>.png` file directly inside the backend's private artifact
/// directory is accepted, so `screen.read_elements` can never be pointed at arbitrary files.
pub fn owned_capture_path(root: &Path, given: &str, prefixes: &[&str]) -> Result<PathBuf> {
    let refused =
        || Error::invalid("capture must be an image returned by this backend's screen capture");
    let given = Path::new(given);
    let name = given
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(refused)?;
    let stem = name.strip_suffix(".png").ok_or_else(refused)?;
    let id = prefixes
        .iter()
        .find_map(|p| stem.strip_prefix(p))
        .ok_or_else(refused)?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(refused());
    }
    let expected = root.join(name);
    if given != expected {
        return Err(refused());
    }
    Ok(expected)
}

/// A run of words on one line separated from its neighbours by a wide gap. Toolbar buttons
/// recognized as a single line ("Save  Cancel") become separate segments.
#[derive(Clone, Debug)]
struct Segment {
    text: String,
    bounds: Rect,
    words: Vec<Word>,
    confidence: f64,
    confidence_source: &'static str,
    line_index: usize,
}

fn word_confidence(word: &Word) -> (f64, &'static str) {
    match word.confidence {
        Some(c) if c.is_finite() => (c.clamp(0.0, 1.0), "engine"),
        _ => (estimate_confidence(&word.text), "estimated"),
    }
}

fn segments(recognition: &Recognition) -> Vec<Segment> {
    let (w, h) = (recognition.width as f64, recognition.height as f64);
    let mut out = Vec::new();
    for (line_index, line) in recognition.lines.iter().enumerate() {
        let Some(line_bounds) = line.bounds.clamp(w, h) else {
            continue;
        };
        let mut words: Vec<Word> = line
            .words
            .iter()
            .filter(|w| !w.text.trim().is_empty())
            .filter_map(|word| {
                word.bounds.clamp(w, h).map(|bounds| Word {
                    text: truncate_chars(word.text.trim(), MAX_TEXT_CHARS),
                    bounds,
                    confidence: word.confidence,
                })
            })
            .collect();
        if words.is_empty() {
            if line.text.trim().is_empty() {
                continue;
            }
            words.push(Word {
                text: truncate_chars(line.text.trim(), MAX_TEXT_CHARS),
                bounds: line_bounds,
                confidence: line.confidence,
            });
        }
        words.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
        let line_height = words
            .iter()
            .map(|w| w.bounds.height)
            .fold(0.0_f64, f64::max)
            .max(1.0);
        let gap_limit = line_height * 1.1;
        let mut current: Vec<Word> = Vec::new();
        for word in words {
            if let Some(last) = current.last()
                && word.bounds.x - last.bounds.right() > gap_limit
            {
                out.extend(make_segment(std::mem::take(&mut current), line_index));
            }
            current.push(word);
        }
        out.extend(make_segment(current, line_index));
    }
    out.sort_by(|a, b| reading_order(&a.bounds, &b.bounds));
    out
}

/// `None` for an empty run of words, which has no box.
fn make_segment(words: Vec<Word>, line_index: usize) -> Option<Segment> {
    let bounds = Rect::union(words.iter().map(|w| &w.bounds))?;
    let text = words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let (confidence, confidence_source) = combined_confidence(&words);
    Some(Segment {
        text,
        bounds,
        words,
        confidence,
        confidence_source,
        line_index,
    })
}

/// Top-to-bottom, then left-to-right; boxes whose vertical centers are within half a line
/// height are on the same visual row.
fn reading_order(a: &Rect, b: &Rect) -> std::cmp::Ordering {
    let (_, ay) = a.center();
    let (_, by) = b.center();
    let tolerance = a.height.min(b.height) / 2.0;
    if (ay - by).abs() <= tolerance {
        a.x.total_cmp(&b.x)
    } else {
        ay.total_cmp(&by)
    }
}

struct Candidate {
    kind: &'static str,
    text: String,
    bounds: Rect,
    words: Vec<Word>,
    confidence: f64,
    confidence_source: &'static str,
    score: u8,
    line_index: usize,
}

fn match_segment(segment: &Segment, query: &str, mode: MatchMode) -> Option<Candidate> {
    let wanted = normalize_name(query);
    let base = |kind, text: String, bounds, words: Vec<Word>, score| Candidate {
        kind,
        text,
        bounds,
        words,
        confidence: segment.confidence,
        confidence_source: segment.confidence_source,
        score,
        line_index: segment.line_index,
    };
    if normalize_name(&segment.text) == wanted {
        return Some(base(
            "text",
            segment.text.clone(),
            segment.bounds,
            segment.words.clone(),
            3,
        ));
    }
    // A run of whole words inside the segment: narrow the box to just those words. This finds
    // a control the recognizer merged with its neighbors ("File Edit View"). With an exact
    // query the run must also match letter case, so "File" is not taken from prose such as
    // "a scratch file".
    let exact = mode == MatchMode::Exact;
    let word_name = |text: &str| {
        if exact {
            let trimmed = text.trim_matches(|c: char| !c.is_alphanumeric());
            trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            normalize_name(text)
        }
    };
    let wanted_words: Vec<String> = if exact {
        query.split_whitespace().map(word_name).collect()
    } else {
        wanted.split(' ').map(str::to_owned).collect()
    };
    let names: Vec<String> = segment.words.iter().map(|w| word_name(&w.text)).collect();
    if wanted_words.len() < names.len() {
        for start in 0..=names.len() - wanted_words.len() {
            if names[start..start + wanted_words.len()] == wanted_words[..] {
                let words = segment.words[start..start + wanted_words.len()].to_vec();
                let Some(bounds) = Rect::union(words.iter().map(|w| &w.bounds)) else {
                    continue;
                };
                let (confidence, source) = combined_confidence(&words);
                let text = words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut candidate = base("text_span", text, bounds, words, 2);
                candidate.confidence = confidence;
                candidate.confidence_source = source;
                return Some(candidate);
            }
        }
    }
    if mode == MatchMode::Contains && normalize(&segment.text).contains(&normalize(query)) {
        return Some(base(
            "text",
            segment.text.clone(),
            segment.bounds,
            segment.words.clone(),
            1,
        ));
    }
    None
}

/// Builds the portable `screen.read_elements` payload from raw recognition.
///
/// `raster` is the same image the recognizer saw (in the same pixels); it is used only for the
/// simple box detection that labels text enclosed by a rectangle as `button_like`.
pub fn build_elements(
    recognition: &Recognition,
    raster: Option<&Raster>,
    options: &ReadOptions,
) -> Value {
    let segments = segments(recognition);
    let mut candidates: Vec<Candidate> = match &options.query {
        Some(query) => segments
            .iter()
            .filter_map(|s| match_segment(s, query, options.match_mode))
            .collect(),
        None => segments
            .into_iter()
            .map(|s| Candidate {
                kind: "text",
                text: s.text,
                bounds: s.bounds,
                words: s.words,
                confidence: s.confidence,
                confidence_source: s.confidence_source,
                score: 0,
                line_index: s.line_index,
            })
            .collect(),
    };
    candidates.retain(|c| c.confidence >= options.min_confidence);
    candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| reading_order(&a.bounds, &b.bounds))
    });
    let total = candidates.len();
    let truncated = total > options.max_elements;
    // Ambiguity is decided on every match, before truncation: with max_elements = 1 a second
    // equally good match must still make the answer ambiguous.
    let best = candidates.first().map(|c| c.score);
    let tied = candidates.iter().filter(|c| Some(c.score) == best).count();
    candidates.truncate(options.max_elements);
    let elements: Vec<Value> = candidates
        .iter()
        .enumerate()
        .map(|(index, c)| {
            let enclosing = raster
                .filter(|_| options.detect_boxes)
                .and_then(|r| find_enclosing_box(r, &c.bounds));
            let kind = if enclosing.is_some() && c.kind == "text" {
                "button_like"
            } else {
                c.kind
            };
            // Clicking the detected control is safer than clicking the glyphs themselves.
            let target = enclosing.unwrap_or(c.bounds);
            let (cx, cy) = target.center();
            let mut element = json!({
                "id": format!("text:{}", index + 1),
                "kind": kind,
                "name": c.text,
                "bounds": c.bounds.json(),
                "center": {"x": cx.round() as i64, "y": cy.round() as i64},
                "confidence": (c.confidence * 1000.0).round() / 1000.0,
                "confidence_source": c.confidence_source,
                "line": c.line_index,
            });
            if let Some(control) = enclosing {
                element["control_bounds"] = control.json();
            }
            if options.include_words {
                element["words"] = c
                    .words
                    .iter()
                    .map(|w| {
                        let (confidence, source) = word_confidence(w);
                        json!({
                            "text": w.text,
                            "bounds": w.bounds.json(),
                            "confidence": (confidence * 1000.0).round() / 1000.0,
                            "confidence_source": source,
                        })
                    })
                    .collect();
            }
            element
        })
        .collect();
    let mut result = json!({
        "engine": recognition.engine.name(),
        "provenance": "ocr",
        "fidelity": "visual",
        "image": {"width": recognition.width, "height": recognition.height},
        "coordinate_space": "capture_image_pixels",
        "elements": elements,
        "total": total,
        "truncated": truncated,
        "trust_note": TRUST_NOTE,
    });
    if options.query.is_some() {
        // Ambiguous when more than one element shares the best match quality.
        result["matches"] = json!(total);
        result["ambiguous"] = json!(tied > 1);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: f64, y: f64, w: f64, conf: Option<f64>) -> Word {
        Word {
            text: text.into(),
            bounds: Rect::new(x, y, w, 14.0),
            confidence: conf,
        }
    }

    fn line(words: Vec<Word>) -> Line {
        let bounds = Rect::union(words.iter().map(|w| &w.bounds)).unwrap();
        Line {
            text: words
                .iter()
                .map(|w| w.text.clone())
                .collect::<Vec<_>>()
                .join(" "),
            bounds,
            confidence: None,
            words,
        }
    }

    fn sample() -> Recognition {
        Recognition {
            engine: Engine::Tesseract,
            width: 800,
            height: 600,
            lines: vec![
                line(vec![
                    word("File", 10.0, 5.0, 28.0, Some(0.96)),
                    word("Edit", 60.0, 5.0, 28.0, Some(0.95)),
                ]),
                line(vec![
                    word("Save", 500.0, 560.0, 36.0, Some(0.93)),
                    word("as", 541.0, 560.0, 16.0, Some(0.90)),
                    word("Cancel", 620.0, 560.0, 50.0, Some(0.97)),
                ]),
                line(vec![word("Project", 10.0, 100.0, 60.0, Some(0.4))]),
            ],
        }
    }

    #[test]
    fn wide_gaps_split_a_line_into_separate_elements() {
        let out = build_elements(&sample(), None, &ReadOptions::default());
        let names: Vec<&str> = out["elements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["File", "Edit", "Project", "Save as", "Cancel"]);
        assert_eq!(out["provenance"], "ocr");
        assert_eq!(out["truncated"], false);
    }

    #[test]
    fn exact_query_finds_the_named_element_and_its_center() {
        let options = ReadOptions {
            query: Some("cancel".into()),
            ..Default::default()
        };
        let out = build_elements(&sample(), None, &options);
        let first = &out["elements"][0];
        assert_eq!(first["name"], "Cancel");
        assert_eq!(first["center"], json!({"x": 645, "y": 567}));
        assert_eq!(first["confidence_source"], "engine");
        assert_eq!(out["ambiguous"], false);
    }

    #[test]
    fn word_run_inside_a_segment_narrows_the_box() {
        let options = ReadOptions {
            query: Some("Save".into()),
            ..Default::default()
        };
        let out = build_elements(&sample(), None, &options);
        let first = &out["elements"][0];
        assert_eq!(first["kind"], "text_span");
        assert_eq!(first["name"], "Save");
        assert_eq!(first["bounds"]["width"], 36);
    }

    #[test]
    fn exact_query_takes_a_word_from_prose_only_with_the_same_letter_case() {
        // Notepad on Windows: the menu bar and a sentence in the document, both recognized.
        let recognition = Recognition {
            engine: Engine::WindowsMediaOcr,
            width: 800,
            height: 600,
            lines: vec![
                line(vec![word("File", 10.0, 5.0, 28.0, None)]),
                line(vec![
                    word("a", 10.0, 80.0, 8.0, None),
                    word("scratch", 22.0, 80.0, 50.0, None),
                    word("file", 76.0, 80.0, 24.0, None),
                ]),
                line(vec![
                    word("Save", 500.0, 560.0, 36.0, None),
                    word("as", 541.0, 560.0, 16.0, None),
                ]),
            ],
        };
        let exact = |query: &str| {
            let options = ReadOptions {
                query: Some(query.into()),
                match_mode: MatchMode::Exact,
                ..Default::default()
            };
            build_elements(&recognition, None, &options)["elements"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(exact("File"), ["File"]);
        // A whole element still matches regardless of case; a span keeps its case.
        assert_eq!(exact("file"), ["File", "file"]);
        assert_eq!(exact("Save"), ["Save"]);
        assert!(exact("save").is_empty());
    }

    #[test]
    fn min_confidence_drops_weak_text() {
        let options = ReadOptions {
            min_confidence: 0.5,
            ..Default::default()
        };
        let out = build_elements(&sample(), None, &options);
        assert!(
            out["elements"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["name"] != "Project")
        );
    }

    #[test]
    fn engines_without_confidence_are_marked_estimated_and_capped() {
        let mut rec = sample();
        rec.engine = Engine::WindowsMediaOcr;
        for line in &mut rec.lines {
            for w in &mut line.words {
                w.confidence = None;
            }
        }
        let out = build_elements(&rec, None, &ReadOptions::default());
        for e in out["elements"].as_array().unwrap() {
            assert_eq!(e["confidence_source"], "estimated");
            assert!(e["confidence"].as_f64().unwrap() <= 0.85);
        }
        assert!(estimate_confidence("Save") > estimate_confidence("~|~"));
    }

    #[test]
    fn estimated_confidence_separates_noise_from_labels() {
        // Windows test (Paint, Blender): a palette read as "oooooooooo" scored 0.85 and a
        // collapsed panel header "> Shading" scored 0.0, so filtering kept noise and dropped
        // labels.
        let mut rec = Recognition {
            engine: Engine::WindowsMediaOcr,
            width: 800,
            height: 600,
            lines: vec![
                line(vec![word("oooooooooo", 10.0, 5.0, 120.0, None)]),
                line(vec![
                    word(">", 10.0, 60.0, 8.0, None),
                    word("Shading", 22.0, 60.0, 50.0, None),
                ]),
                line(vec![word("c9v", 10.0, 120.0, 24.0, None)]),
                line(vec![word("Location", 10.0, 180.0, 60.0, None)]),
            ],
        };
        let out = build_elements(&rec, None, &ReadOptions::default());
        let confidence = |name: &str| {
            out["elements"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"] == name)
                .unwrap()["confidence"]
                .as_f64()
                .unwrap()
        };
        assert!(confidence("oooooooooo") < 0.4);
        assert!(confidence("> Shading") >= 0.8);
        assert!(confidence("c9v") < 0.6);
        assert!(confidence("Location") >= 0.8);
        // A filter at 0.6 now keeps the labels and drops the noise.
        let filtered = build_elements(
            &rec,
            None,
            &ReadOptions {
                min_confidence: 0.6,
                ..Default::default()
            },
        );
        let names: Vec<&str> = filtered["elements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["> Shading", "Location"]);
        // Units and versions are not noise.
        assert!(estimate_confidence("10px") >= 0.8);
        assert!(estimate_confidence("52.1") >= 0.8);
        assert!(estimate_confidence("0°") >= 0.6);
        // Engine-reported values are left alone.
        rec.lines[0].words[0].confidence = Some(0.9);
        let out = build_elements(&rec, None, &ReadOptions::default());
        assert_eq!(out["elements"][0]["confidence_source"], "engine");
        assert_eq!(out["elements"][0]["confidence"], 0.9);
    }

    #[test]
    fn ambiguity_counts_matches_beyond_max_elements() {
        let rec = Recognition {
            engine: Engine::Tesseract,
            width: 800,
            height: 600,
            lines: vec![
                line(vec![word("Save", 10.0, 5.0, 36.0, Some(0.9))]),
                line(vec![word("Save", 10.0, 300.0, 36.0, Some(0.9))]),
            ],
        };
        let options = ReadOptions {
            query: Some("Save".into()),
            match_mode: MatchMode::Exact,
            max_elements: 1,
            ..Default::default()
        };
        let out = build_elements(&rec, None, &options);
        assert_eq!(out["elements"].as_array().unwrap().len(), 1);
        assert_eq!(out["matches"], 2);
        assert_eq!(out["ambiguous"], true);
        assert_eq!(out["truncated"], true);
    }

    #[test]
    fn a_second_pass_only_adds_words_the_first_one_missed() {
        let first = Recognition {
            engine: Engine::Tesseract,
            width: 400,
            height: 100,
            lines: vec![line(vec![
                word("1.0(", 10.0, 10.0, 30.0, Some(0.9)),
                word("48", 100.0, 10.0, 14.0, Some(0.9)),
            ])],
        };
        let second = Recognition {
            lines: vec![line(vec![
                word("1.000", 9.0, 10.0, 34.0, Some(0.95)),
                word("48", 100.0, 10.0, 14.0, Some(0.9)),
                word("72", 150.0, 10.0, 14.0, Some(0.8)),
            ])],
            ..first.clone()
        };
        let merged = first.merge_missing(second);
        let words: Vec<&str> = merged
            .lines
            .iter()
            .flat_map(|l| l.words.iter().map(|w| w.text.as_str()))
            .collect();
        assert_eq!(words, ["1.0(", "48", "72"]);
        assert_eq!(merged.lines[1].confidence, Some(0.8));
    }

    #[test]
    fn truncation_is_reported() {
        let options = ReadOptions {
            max_elements: 2,
            ..Default::default()
        };
        let out = build_elements(&sample(), None, &options);
        assert_eq!(out["elements"].as_array().unwrap().len(), 2);
        assert_eq!(out["total"], 5);
        assert_eq!(out["truncated"], true);
    }

    #[test]
    fn options_reject_out_of_contract_values() {
        assert!(ReadOptions::from_args(&json!({"max_elements": 0})).is_err());
        assert!(ReadOptions::from_args(&json!({"min_confidence": 1.5})).is_err());
        assert!(ReadOptions::from_args(&json!({"query": "   "})).is_err());
        assert!(ReadOptions::from_args(&json!({"languages": ["en US"]})).is_err());
        assert!(ReadOptions::from_args(&json!({"match": "regex"})).is_err());
        let ok = ReadOptions::from_args(
            &json!({"query": "Save", "match": "exact", "languages": ["en-US", "es"]}),
        )
        .unwrap();
        assert_eq!(ok.match_mode, MatchMode::Exact);
        assert_eq!(ok.languages, ["en-US", "es"]);
    }

    #[test]
    fn only_own_capture_artifacts_are_accepted() {
        let root = Path::new("/run/semwright/artifacts");
        let good = "/run/semwright/artifacts/capture-0123456789abcdef0123456789abcdef.png";
        assert_eq!(
            owned_capture_path(root, good, &["capture-"]).unwrap(),
            Path::new(good)
        );
        for bad in [
            "/etc/passwd",
            "/run/semwright/artifacts/../capture-0123456789abcdef0123456789abcdef.png",
            "/tmp/capture-0123456789abcdef0123456789abcdef.png",
            "/run/semwright/artifacts/capture-xyz.png",
            "/run/semwright/artifacts/stream-0123456789abcdef0123456789abcdef.png",
            "capture-0123456789abcdef0123456789abcdef.png",
        ] {
            assert!(
                owned_capture_path(root, bad, &["capture-"]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn boxes_outside_the_image_are_clamped_or_dropped() {
        let rec = Recognition {
            engine: Engine::AppleVision,
            width: 100,
            height: 100,
            lines: vec![
                Line {
                    text: "Edge".into(),
                    bounds: Rect::new(90.0, 90.0, 30.0, 30.0),
                    confidence: Some(0.9),
                    words: vec![],
                },
                Line {
                    text: "Gone".into(),
                    bounds: Rect::new(200.0, 200.0, 10.0, 10.0),
                    confidence: Some(0.9),
                    words: vec![],
                },
            ],
        };
        let out = build_elements(&rec, None, &ReadOptions::default());
        let elements = out["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 1);
        assert_eq!(
            elements[0]["bounds"],
            json!({"x":90,"y":90,"width":10,"height":10})
        );
    }
}
