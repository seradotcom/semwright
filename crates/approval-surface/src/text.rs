//! Text measuring and drawing with the person's own fonts.
use crate::{card::Rect, theme::Color};
use parley::{
    FontContext, FontFamily, FontFamilyName, FontWeight, GenericFamily, Layout, LayoutContext,
    LineHeight, OverflowWrap, PositionedLayoutItem, StyleProperty,
};
use semwright_types::{Error, Result};
use std::borrow::Cow;
use swash::{
    FontRef,
    scale::{Render, ScaleContext, Source, StrikeWith, image::Content},
    zeno::{Angle, Format, Transform, Vector},
};
use tiny_skia::{Pixmap, PremultipliedColorU8};

/// The card's four text styles, in pixels at normal scale.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Style {
    Title,
    Text,
    Small,
    SmallBold,
}

impl Style {
    fn size(self) -> (f32, FontWeight) {
        match self {
            Self::Title => (20.0, FontWeight::SEMI_BOLD),
            Self::Text => (14.0, FontWeight::NORMAL),
            Self::Small => (12.0, FontWeight::NORMAL),
            Self::SmallBold => (12.0, FontWeight::SEMI_BOLD),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    /// Wrapped lines from the top left.
    Wrapped,
    /// One line, vertically centered, cut with an ellipsis when it does not fit.
    Left,
    Center,
}

/// Text laid out in lines. Colors are chosen when it is drawn.
type Lines = Layout<()>;

pub(crate) struct Fonts {
    fonts: FontContext,
    layouts: LayoutContext<()>,
    glyphs: ScaleContext,
}

impl Fonts {
    /// Reads the installed fonts, which can take a moment. Fails when there are none: a card
    /// without readable text must never be shown.
    pub fn new() -> Result<Self> {
        let mut fonts = FontContext::new();
        if fonts.collection.family_names().next().is_none() {
            return Err(Error::unavailable(
                "The approval card needs at least one installed font",
            ));
        }
        Ok(Self {
            fonts,
            layouts: LayoutContext::new(),
            glyphs: ScaleContext::new(),
        })
    }

    /// Lines of `text`, wrapped to `width` if there is one.
    fn layout(&mut self, text: &str, style: Style, width: Option<i32>, scale: f32) -> Lines {
        const FAMILIES: [FontFamilyName<'static>; 2] = [
            FontFamilyName::Generic(GenericFamily::SystemUi),
            FontFamilyName::Generic(GenericFamily::SansSerif),
        ];
        let (size, weight) = style.size();
        let size = size * scale;
        let mut builder = self
            .layouts
            .ranged_builder(&mut self.fonts, text, 1.0, true);
        builder.push_default(FontFamily::List(Cow::Borrowed(&FAMILIES)));
        builder.push_default(StyleProperty::FontSize(size));
        builder.push_default(StyleProperty::FontWeight(weight));
        builder.push_default(LineHeight::Absolute((size * 1.32).round().max(1.0)));
        builder.push_default(OverflowWrap::Anywhere);
        let mut lines = builder.build(text);
        lines.break_all_lines(width.map(|width| width.max(1) as f32));
        lines
    }

    /// `text` on one line, cut with an ellipsis when it is wider than `width`.
    fn single(&mut self, text: &str, style: Style, width: i32, scale: f32) -> Lines {
        let text = text.replace(['\n', '\r'], " ");
        let whole = self.layout(&text, style, None, scale);
        if extent(&whole).0 <= width {
            return whole;
        }
        let cuts: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
        // The longest start that fits; the ellipsis alone is the shortest.
        let (mut fits, mut too_long) = (0, cuts.len());
        let mut best = self.layout("\u{2026}", style, None, scale);
        while too_long - fits > 1 {
            let middle = fits.midpoint(too_long);
            let cut = format!("{}\u{2026}", text[..cuts[middle]].trim_end());
            let lines = self.layout(&cut, style, None, scale);
            if extent(&lines).0 <= width {
                (fits, best) = (middle, lines);
            } else {
                too_long = middle;
            }
        }
        best
    }

    /// The width and height `text` takes when wrapped to `width`.
    pub fn measure(&mut self, text: &str, style: Style, width: i32, scale: f32) -> (i32, i32) {
        extent(&self.layout(text, style, Some(width), scale))
    }

    /// The width and height of `text` on one line.
    pub fn measure_line(&mut self, text: &str, style: Style, scale: f32) -> (i32, i32) {
        extent(&self.layout(text, style, None, scale))
    }

    /// Draw `text` in `rect`, touching only pixels between the rows `clip`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        style: Style,
        color: Color,
        rect: Rect,
        place: Place,
        clip: Option<(i32, i32)>,
        scale: f32,
    ) {
        let lines = match place {
            Place::Wrapped => self.layout(text, style, Some(rect.width()), scale),
            Place::Left | Place::Center => self.single(text, style, rect.width(), scale),
        };
        let (width, height) = extent(&lines);
        let left = match place {
            Place::Center => rect.left + (rect.width() - width) / 2,
            Place::Wrapped | Place::Left => rect.left,
        };
        let top = match place {
            Place::Wrapped => rect.top,
            Place::Left | Place::Center => rect.top + (rect.height() - height) / 2,
        };
        let (first, last) = clip.unwrap_or((0, i32::MAX));
        let mut paper = Paper {
            rows: first.max(0)..last.min(pixmap.height() as i32),
            width: pixmap.width() as i32,
            pixels: pixmap.pixels_mut(),
        };
        for line in lines.lines() {
            let metrics = line.metrics();
            if top + metrics.block_max_coord.ceil() as i32 <= paper.rows.start
                || top + metrics.block_min_coord.floor() as i32 >= paper.rows.end
            {
                continue;
            }
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(run) = item {
                    draw_run(&mut self.glyphs, &mut paper, &run, color, (left, top));
                }
            }
        }
    }
}

/// The pixels text may touch.
struct Paper<'a> {
    pixels: &'a mut [PremultipliedColorU8],
    width: i32,
    rows: std::ops::Range<i32>,
}

impl Paper<'_> {
    fn blend(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if (0..self.width).contains(&x) && self.rows.contains(&y) {
            blend(&mut self.pixels[(y * self.width + x) as usize], color);
        }
    }
}

fn draw_run(
    glyphs: &mut ScaleContext,
    paper: &mut Paper<'_>,
    run: &parley::GlyphRun<'_, ()>,
    Color(red, green, blue): Color,
    (left, top): (i32, i32),
) {
    let font = run.run().font();
    let Some(face) = FontRef::from_index(font.data.as_ref(), font.index as usize) else {
        return;
    };
    let synthesis = run.run().synthesis();
    let size = run.run().font_size();
    let mut scaler = glyphs
        .builder(face)
        .size(size)
        .hint(false)
        .normalized_coords(
            run.run()
                .normalized_coords()
                .iter()
                .map(|coord| coord.to_bits()),
        )
        .build();
    for glyph in run.positioned_glyphs() {
        let Ok(id) = u16::try_from(glyph.id) else {
            continue;
        };
        // Sharp rows, and quarter-pixel steps along the line.
        let x = (glyph.x * 4.0).round() / 4.0;
        let y = glyph.y.round();
        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ]);
        render
            .format(Format::Alpha)
            .offset(Vector::new(x.fract(), 0.0))
            .embolden(if synthesis.embolden() {
                size / 32.0
            } else {
                0.0
            })
            .transform(
                synthesis
                    .skew()
                    .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO)),
            );
        let Some(image) = render.render(&mut scaler, id) else {
            continue;
        };
        let left = left + x.trunc() as i32 + image.placement.left;
        let top = top + y as i32 - image.placement.top;
        let width = image.placement.width as usize;
        if width == 0 {
            continue;
        }
        match image.content {
            Content::Mask | Content::SubpixelMask => {
                for (index, alpha) in image.data.iter().enumerate() {
                    paper.blend(
                        left + (index % width) as i32,
                        top + (index / width) as i32,
                        [red, green, blue, *alpha],
                    );
                }
            }
            Content::Color => {
                for (index, pixel) in image.data.as_chunks::<4>().0.iter().enumerate() {
                    paper.blend(
                        left + (index % width) as i32,
                        top + (index / width) as i32,
                        *pixel,
                    );
                }
            }
        }
    }
}

fn extent(lines: &Lines) -> (i32, i32) {
    (lines.width().ceil() as i32, lines.height().ceil() as i32)
}

/// Draw `color` over an opaque pixel.
fn blend(pixel: &mut PremultipliedColorU8, [red, green, blue, alpha]: [u8; 4]) {
    let alpha = u32::from(alpha);
    let mix = |over: u8, under: u8| {
        ((u32::from(over) * alpha + u32::from(under) * (255 - alpha) + 127) / 255) as u8
    };
    if let Some(mixed) = PremultipliedColorU8::from_rgba(
        mix(red, pixel.red()),
        mix(green, pixel.green()),
        mix(blue, pixel.blue()),
        255,
    ) {
        *pixel = mixed;
    }
}
