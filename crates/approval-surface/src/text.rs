//! Text measuring and drawing with the person's own fonts.
use crate::{card::Rect, theme::Color};
use cosmic_text::{
    Align, Attrs, Buffer, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Metrics, Shaping,
    SwashCache, Weight, Wrap,
};
use semwright_types::{Error, Result};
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
    fn size(self) -> (f32, Weight) {
        match self {
            Self::Title => (20.0, Weight::SEMIBOLD),
            Self::Text => (14.0, Weight::NORMAL),
            Self::Small => (12.0, Weight::NORMAL),
            Self::SmallBold => (12.0, Weight::SEMIBOLD),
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

pub(crate) struct Fonts {
    system: FontSystem,
    cache: SwashCache,
}

impl Fonts {
    /// Reads the installed fonts, which can take a moment. Fails when there are none: a card
    /// without readable text must never be shown.
    pub fn new() -> Result<Self> {
        let mut system = FontSystem::new();
        if system.db().is_empty() {
            return Err(Error::unavailable(
                "The approval card needs at least one installed font",
            ));
        }
        #[cfg(target_os = "macos")]
        system.db_mut().set_sans_serif_family("Helvetica Neue");
        // Without a usable sans-serif family, the first installed family is better than none.
        let sans = cosmic_text::fontdb::Query {
            families: &[Family::SansSerif],
            ..Default::default()
        };
        if system.db().query(&sans).is_none() {
            let first = system
                .db()
                .faces()
                .find(|face| !face.monospaced)
                .or_else(|| system.db().faces().next())
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone());
            if let Some(name) = first {
                system.db_mut().set_sans_serif_family(name);
            }
        }
        Ok(Self {
            system,
            cache: SwashCache::new(),
        })
    }

    fn layout(
        &mut self,
        text: &str,
        style: Style,
        width: Option<i32>,
        place: Place,
        scale: f32,
    ) -> Buffer {
        let (size, weight) = style.size();
        let size = size * scale;
        let mut buffer = Buffer::new(
            &mut self.system,
            Metrics::new(size, (size * 1.32).round().max(1.0)),
        );
        let single = place != Place::Wrapped;
        buffer.set_wrap(if single {
            Wrap::None
        } else {
            Wrap::WordOrGlyph
        });
        if single && width.is_some() {
            buffer.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
        }
        buffer.set_size(width.map(|width| width.max(1) as f32), None);
        let attrs = Attrs::new().family(Family::SansSerif).weight(weight);
        let align = (place == Place::Center).then_some(Align::Center);
        buffer.set_text(text, &attrs, Shaping::Advanced, align);
        buffer.shape_until_scroll(&mut self.system, false);
        buffer
    }

    /// The width and height `text` takes when wrapped to `width`.
    pub fn measure(&mut self, text: &str, style: Style, width: i32, scale: f32) -> (i32, i32) {
        extent(&self.layout(text, style, Some(width), Place::Wrapped, scale))
    }

    /// The width and height of `text` on one line.
    pub fn measure_line(&mut self, text: &str, style: Style, scale: f32) -> (i32, i32) {
        extent(&self.layout(text, style, None, Place::Left, scale))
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
        let mut buffer = self.layout(text, style, Some(rect.width()), place, scale);
        let top = match place {
            Place::Wrapped => rect.top,
            _ => rect.top + (rect.height() - extent(&buffer).1) / 2,
        };
        let (first, last) = clip.unwrap_or((0, i32::MAX));
        let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
        let pixels = pixmap.pixels_mut();
        let Color(red, green, blue) = color;
        buffer.draw(
            &mut self.system,
            &mut self.cache,
            cosmic_text::Color::rgb(red, green, blue),
            |x, y, w, h, color| {
                for y in (y + top).max(first).max(0)..(y + top + h as i32).min(last).min(height) {
                    for x in (x + rect.left).max(0)..(x + rect.left + w as i32).min(width) {
                        blend(&mut pixels[(y * width + x) as usize], color);
                    }
                }
            },
        );
    }
}

fn extent(buffer: &Buffer) -> (i32, i32) {
    buffer.layout_runs().fold((0, 0), |(width, height), run| {
        (
            width.max(run.line_w.ceil() as i32),
            height.max((run.line_top + run.line_height).ceil() as i32),
        )
    })
}

/// Draw `color` over an opaque pixel.
fn blend(pixel: &mut PremultipliedColorU8, color: cosmic_text::Color) {
    let alpha = u32::from(color.a());
    let mix = |over: u8, under: u8| {
        ((u32::from(over) * alpha + u32::from(under) * (255 - alpha) + 127) / 255) as u8
    };
    if let Some(mixed) = PremultipliedColorU8::from_rgba(
        mix(color.r(), pixel.red()),
        mix(color.g(), pixel.green()),
        mix(color.b(), pixel.blue()),
        255,
    ) {
        *pixel = mixed;
    }
}
