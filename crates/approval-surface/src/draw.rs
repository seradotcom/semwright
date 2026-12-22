//! Draws the card into a picture the window layers copy to the screen.
use crate::{
    Indicator,
    card::{
        Card, DETAILS_INSET, ICON, ICON_TILE, LAST_CALL, MARK, PADDING, Part, Press, Rect, STRIPE,
        toggle_label,
    },
    text::{Fonts, Place, Style},
    theme::{
        BADGE_PAUSED, BADGE_WAITING, BADGE_WORKING, BLACK, Color, MARK_BLUE, MARK_CREAM, Theme,
    },
};
use std::time::Instant;
use tiny_skia::{
    BlendMode, FillRule, FilterQuality, IntSize, LineCap, LineJoin, Paint, PathBuilder, Pixmap,
    PixmapPaint, Stroke, Transform,
};

/// A program's icon: `width * height` RGBA pixels, not premultiplied.
#[derive(Clone)]
pub struct IconImage {
    pixels: Pixmap,
}

impl IconImage {
    /// `None` when the size is zero, larger than 1024 pixels, or does not match the data.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        if width > 1024 || height > 1024 || rgba.len() != (width * height * 4) as usize {
            return None;
        }
        let data = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[red, green, blue, alpha]| {
                let color = tiny_skia::ColorU8::from_rgba(*red, *green, *blue, *alpha);
                let color = color.premultiply();
                [color.red(), color.green(), color.blue(), color.alpha()]
            })
            .collect();
        let pixels = Pixmap::from_vec(data, IntSize::from_wh(width, height)?)?;
        Some(Self { pixels })
    }
}

fn paint(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.0, color.1, color.2, 255);
    paint.anti_alias = true;
    paint
}

fn fill(pixmap: &mut Pixmap, rect: Rect, color: Color) {
    if let Some(rect) = tiny_skia::Rect::from_ltrb(
        rect.left as f32,
        rect.top as f32,
        rect.right as f32,
        rect.bottom as f32,
    ) {
        let mut paint = paint(color);
        paint.anti_alias = false;
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn round_path(rect: Rect, radius: f32, inset: f32) -> Option<tiny_skia::Path> {
    let (left, top) = (rect.left as f32 + inset, rect.top as f32 + inset);
    let (right, bottom) = (rect.right as f32 - inset, rect.bottom as f32 - inset);
    if right <= left || bottom <= top {
        return None;
    }
    let radius = radius.min((right - left) / 2.0).min((bottom - top) / 2.0);
    // 0.5523 of the radius approximates a quarter circle.
    let reach = radius * (1.0 - 0.5523);
    let mut path = PathBuilder::new();
    path.move_to(left + radius, top);
    path.line_to(right - radius, top);
    path.cubic_to(right - reach, top, right, top + reach, right, top + radius);
    path.line_to(right, bottom - radius);
    path.cubic_to(
        right,
        bottom - reach,
        right - reach,
        bottom,
        right - radius,
        bottom,
    );
    path.line_to(left + radius, bottom);
    path.cubic_to(
        left + reach,
        bottom,
        left,
        bottom - reach,
        left,
        bottom - radius,
    );
    path.line_to(left, top + radius);
    path.cubic_to(left, top + reach, left + reach, top, left + radius, top);
    path.close();
    path.finish()
}

/// A rounded rectangle with a one-pixel edge, cut to the rows `clip`.
fn rounded(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    inside: Color,
    edge: Color,
    clip: Option<(i32, i32)>,
) {
    let mask = clip.and_then(|(first, last)| {
        let mut mask = tiny_skia::Mask::new(pixmap.width(), pixmap.height())?;
        let band =
            tiny_skia::Rect::from_ltrb(0.0, first as f32, pixmap.width() as f32, last as f32)?;
        mask.fill_path(
            &PathBuilder::from_rect(band),
            FillRule::Winding,
            false,
            Transform::identity(),
        );
        Some(mask)
    });
    if let Some(path) = round_path(rect, radius, 0.5) {
        let identity = Transform::identity();
        pixmap.fill_path(
            &path,
            &paint(inside),
            FillRule::Winding,
            identity,
            mask.as_ref(),
        );
        let stroke = Stroke::default();
        pixmap.stroke_path(&path, &paint(edge), &stroke, identity, mask.as_ref());
    }
}

/// Semwright's mark, as in `docs/assets/semwright-mark.svg`.
fn draw_mark(pixmap: &mut Pixmap, left: i32, top: i32, size: i32) {
    if let Some(tile) = round_path(
        Rect::new(left, top, left + size, top + size),
        size as f32 * 11.0 / 40.0,
        0.0,
    ) {
        pixmap.fill_path(
            &tile,
            &paint(MARK_BLUE),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    draw_glyph(pixmap, left, top, size, MARK_CREAM);
}

/// The figure inside the mark.
fn draw_glyph(pixmap: &mut Pixmap, left: i32, top: i32, size: i32, color: Color) {
    let mut path = PathBuilder::new();
    path.move_to(28.0, 11.0);
    path.line_to(14.0, 11.0);
    path.cubic_to(11.24, 11.0, 9.0, 13.24, 9.0, 16.0);
    path.cubic_to(9.0, 18.76, 11.24, 21.0, 14.0, 21.0);
    path.line_to(26.0, 21.0);
    path.cubic_to(28.21, 21.0, 30.0, 22.79, 30.0, 25.0);
    path.cubic_to(30.0, 27.21, 28.21, 29.0, 26.0, 29.0);
    path.line_to(11.0, 29.0);
    path.move_to(28.0, 7.0);
    path.line_to(28.0, 15.0);
    path.move_to(11.0, 25.0);
    path.line_to(11.0, 33.0);
    if let Some(path) = path.finish() {
        let stroke = Stroke {
            width: 3.0,
            line_cap: LineCap::Square,
            line_join: LineJoin::Miter,
            ..Stroke::default()
        };
        let unit = size as f32 / 40.0;
        let place = Transform::from_scale(unit, unit).post_translate(left as f32, top as f32);
        pixmap.stroke_path(&path, &paint(color), &stroke, place, None);
    }
}

/// The status icon, `size` pixels wide: the mark, with a dot while Semwright works, a larger one
/// while a question waits, and two bars while paused. `plain` is one color on a clear
/// background, for menu bars that color icons themselves.
pub(crate) fn status_icon(size: i32, indicator: Indicator, plain: bool) -> Option<Pixmap> {
    let side = u32::try_from(size).ok()?;
    let mut icon = Pixmap::new(side, side)?;
    if plain {
        draw_glyph(&mut icon, 0, 0, size, BLACK);
    } else {
        draw_mark(&mut icon, 0, 0, size);
    }
    let unit = size as f32 / 40.0;
    let identity = Transform::identity();
    let (radius, color) = match indicator {
        Indicator::Idle => return Some(icon),
        Indicator::Working => (7.0, BADGE_WORKING),
        Indicator::Waiting => (10.0, BADGE_WAITING),
        Indicator::Paused => (10.0, BADGE_PAUSED),
    };
    let center = (39.0 - radius) * unit;
    let circle = |radius: f32| PathBuilder::from_circle(center, center, radius * unit);
    // A clear ring keeps the badge apart from the figure behind it.
    let clear = Paint {
        blend_mode: BlendMode::Clear,
        ..paint(BLACK)
    };
    icon.fill_path(
        &circle(radius + 2.0)?,
        &clear,
        FillRule::Winding,
        identity,
        None,
    );
    let color = if plain { BLACK } else { color };
    icon.fill_path(
        &circle(radius)?,
        &paint(color),
        FillRule::Winding,
        identity,
        None,
    );
    if indicator == Indicator::Paused {
        let inside = if plain { clear } else { paint(MARK_CREAM) };
        for left in [-4.0, 1.0] {
            let left = center + left * unit;
            let bar =
                tiny_skia::Rect::from_xywh(left, center - 5.0 * unit, 3.0 * unit, 10.0 * unit)?;
            icon.fill_rect(bar, &inside, identity, None);
        }
    }
    Some(icon)
}

/// The small arrow after "Details", down when it opens and up when it closes.
fn chevron(pixmap: &mut Pixmap, toggle: Rect, color: Color, open: bool, scale: f32) {
    let (arm, right) = (3.5 * scale, toggle.right as f32 - scale);
    let middle = (toggle.top + toggle.bottom) as f32 / 2.0 + 0.5 * scale;
    let lift = if open { arm / 2.0 } else { -arm / 2.0 };
    let mut path = PathBuilder::new();
    path.move_to(right - 2.0 * arm, middle + lift);
    path.line_to(right - arm, middle - lift);
    path.line_to(right, middle + lift);
    if let Some(path) = path.finish() {
        let stroke = Stroke {
            width: 1.3 * scale,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
    }
}

/// The program's icon on a tile, or its first letter while there is none.
fn draw_program(
    pixmap: &mut Pixmap,
    fonts: &mut Fonts,
    theme: &Theme,
    card: &Card,
    program: &str,
    icon: Option<&IconImage>,
) {
    let size = card.px(ICON_TILE);
    let (left, top) = (card.px(PADDING), card.heading_rect.top);
    let tile = Rect::new(left, top, left + size, top + size);
    let radius = 10.0 * card.scale;
    rounded(pixmap, tile, radius, theme.details, theme.line, None);
    if let Some(IconImage { pixels }) = icon {
        let shown = card.px(ICON) as f32;
        let fit = shown / pixels.width().max(pixels.height()) as f32;
        let inset = |length: u32| (size as f32 - length as f32 * fit) / 2.0;
        let place = Transform::from_scale(fit, fit).post_translate(
            left as f32 + inset(pixels.width()),
            top as f32 + inset(pixels.height()),
        );
        let paint = PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..PixmapPaint::default()
        };
        pixmap.draw_pixmap(0, 0, pixels.as_ref(), &paint, place, None);
        return;
    }
    let letter: String = program
        .chars()
        .find(|character| character.is_alphanumeric())
        .map(|character| character.to_uppercase().collect())
        .unwrap_or_default();
    fonts.draw(
        pixmap,
        &letter,
        Style::Title,
        theme.accent,
        tile,
        Place::Center,
        None,
        card.scale,
    );
}

/// The whole card as opaque pixels. `armed` only decides how the buttons look.
pub(crate) fn render(
    card: &Card,
    fonts: &mut Fonts,
    theme: &Theme,
    icon: Option<&IconImage>,
    armed: bool,
    now: Instant,
) -> Option<Pixmap> {
    let (width, height) = card.size;
    let mut pixmap = Pixmap::new(width.try_into().ok()?, height.try_into().ok()?)?;
    let picture = &mut pixmap;
    let scale = card.scale;
    let client = Rect::new(0, 0, width, height);
    fill(picture, client, theme.background);
    // A line in Semwright's color, or the warning color for an action that needs care.
    let stripe = if card.content.warning.is_some() {
        theme.caution
    } else {
        theme.accent
    };
    fill(picture, Rect::new(0, 0, width, card.px(STRIPE)), stripe);

    // Who is asking, and how many more questions wait.
    let (padding, mark) = (card.px(PADDING), card.px(MARK));
    let caption = Rect::new(
        padding,
        card.px(STRIPE + 14),
        width - padding,
        card.heading_rect.top - card.px(16),
    );
    let mark_top = (caption.top + caption.bottom - mark) / 2;
    draw_mark(picture, padding, mark_top, mark);
    let name = Rect {
        left: padding + mark + card.px(8),
        ..caption
    };
    fonts.draw(
        picture,
        "Semwright",
        Style::SmallBold,
        theme.text,
        name,
        Place::Left,
        None,
        scale,
    );
    if card.waiting > 0 {
        let waiting = format!("{} more waiting", card.waiting);
        let text = fonts.measure_line(&waiting, Style::Small, scale).0;
        let pill = Rect::new(
            caption.right - text - card.px(20),
            mark_top,
            caption.right,
            mark_top + mark,
        );
        let radius = mark as f32 / 2.0;
        rounded(picture, pill, radius, theme.details, theme.details, None);
        fonts.draw(
            picture,
            &waiting,
            Style::Small,
            theme.muted,
            pill,
            Place::Center,
            None,
            scale,
        );
    }
    if let Some(program) = &card.content.program {
        draw_program(picture, fonts, theme, card, program, icon);
    }
    fonts.draw(
        picture,
        &card.content.heading,
        Style::Title,
        theme.text,
        card.heading_rect,
        Place::Wrapped,
        None,
        scale,
    );
    draw_body(picture, fonts, theme, card, armed);
    draw_footer(picture, fonts, theme, card, armed, now);
    // A thin edge, so the card stands out on a background of its own color.
    for edge in [
        Rect::new(0, height - 1, width, height),
        Rect::new(0, card.px(STRIPE), 1, height),
        Rect::new(width - 1, card.px(STRIPE), width, height),
    ] {
        fill(picture, edge, theme.edge);
    }
    Some(pixmap)
}

fn draw_body(picture: &mut Pixmap, fonts: &mut Fonts, theme: &Theme, card: &Card, armed: bool) {
    let scale = card.scale;
    let clip = Some((card.body_rect.top, card.body_rect.bottom));
    for (part, rect) in &card.parts {
        let rect = card.in_body(*rect);
        match part {
            Part::Lead => fonts.draw(
                picture,
                &card.content.lead,
                Style::Text,
                theme.muted,
                rect,
                Place::Wrapped,
                clip,
                scale,
            ),
            Part::Notes => fonts.draw(
                picture,
                &card.content.notes,
                Style::Small,
                theme.muted,
                rect,
                Place::Wrapped,
                clip,
                scale,
            ),
            Part::Warning => {
                let radius = 4.0 * scale;
                rounded(picture, rect, radius, theme.warning, theme.warning, clip);
                fonts.draw(
                    picture,
                    card.content.warning.as_deref().unwrap_or_default(),
                    Style::SmallBold,
                    theme.warning_text,
                    rect,
                    Place::Center,
                    clip,
                    scale,
                );
            }
            Part::Toggle => {
                let hot = [card.hover, card.pressed].contains(&Some(Press::Toggle));
                let color = match (armed, hot) {
                    (false, _) => theme.disabled,
                    (true, true) => theme.text,
                    (true, false) => theme.muted,
                };
                fonts.draw(
                    picture,
                    toggle_label(&card.content),
                    Style::SmallBold,
                    color,
                    rect,
                    Place::Left,
                    clip,
                    scale,
                );
                if rect.top >= card.body_rect.top && rect.bottom <= card.body_rect.bottom {
                    chevron(picture, rect, color, card.content.details_open, scale);
                }
            }
            Part::Details => {
                let radius = 6.0 * scale;
                rounded(picture, rect, radius, theme.details, theme.details, clip);
                fonts.draw(
                    picture,
                    &card.content.details,
                    Style::Small,
                    theme.text,
                    rect.inset(card.px(DETAILS_INSET)),
                    Place::Wrapped,
                    clip,
                    scale,
                );
            }
        }
    }
    if card.body_height > card.body_rect.height() + card.scroll {
        let hint = Rect {
            top: card.body_rect.bottom,
            bottom: card.footer_top,
            ..card.body_rect
        };
        fonts.draw(
            picture,
            "Scroll for more",
            Style::Small,
            theme.muted,
            hint,
            Place::Left,
            None,
            scale,
        );
    }
}

fn draw_footer(
    picture: &mut Pixmap,
    fonts: &mut Fonts,
    theme: &Theme,
    card: &Card,
    armed: bool,
    now: Instant,
) {
    let (width, height) = card.size;
    let (scale, top) = (card.scale, card.footer_top);
    fill(picture, Rect::new(0, top, width, height), theme.footer);
    fill(picture, Rect::new(0, top, width, top + 1), theme.line);
    if let Some((left, part)) = card.time_left(now) {
        let (bar, text) = if left <= LAST_CALL {
            (theme.caution, theme.caution)
        } else {
            (theme.edge, theme.muted)
        };
        let right = (width as f32 * part) as i32;
        fill(picture, Rect::new(0, top, right, top + card.px(2)), bar);
        // Rounded up, so it never says 0:00 while an answer still counts.
        let seconds = left.as_millis().div_ceil(1000);
        let label = format!("Declines by itself in {}:{:02}", seconds / 60, seconds % 60);
        let below = card
            .button_rects
            .last()
            .map_or(top, |rect| rect.bottom + card.px(6));
        fonts.draw(
            picture,
            &label,
            Style::Small,
            text,
            Rect::new(0, below, width, height - card.px(10)),
            Place::Center,
            None,
            scale,
        );
    }
    for (index, (rect, label)) in card
        .button_rects
        .iter()
        .zip(&card.content.buttons)
        .enumerate()
    {
        let this = Some(Press::Button(index));
        let hot = card.hover == this;
        let (inside, edge, text) = if card.pressed == this {
            (theme.pressed, theme.pressed, theme.pressed_text)
        } else if !armed {
            (theme.footer, theme.line, theme.disabled)
        } else if card.content.primary == Some(index) {
            let color = if hot {
                theme.accent_hover
            } else {
                theme.accent
            };
            (color, color, theme.accent_text)
        } else if hot {
            (theme.button_hover, theme.edge, theme.text)
        } else {
            (theme.button, theme.edge, theme.text)
        };
        rounded(picture, *rect, 5.0 * scale, inside, edge, None);
        fonts.draw(
            picture,
            label,
            Style::Text,
            text,
            rect.inset(card.px(4)),
            Place::Center,
            None,
            scale,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Appearance, CardContent};
    use std::time::Duration;

    fn sample() -> CardContent {
        CardContent {
            heading: "Let the agent work in Notepad?".into(),
            lead: "It can read this app, press its buttons and type in it until the app closes or this session ends.".into(),
            warning: Some("This may not be undone".into()),
            notes: "First step: Press \"Save\" in Notepad.".into(),
            details: "Command: ui.invoke\nRisk: Mutating".into(),
            details_open: true,
            program: Some("Notepad".into()),
            executable: None,
            buttons: vec!["For this task".into(), "Only look".into(), "Decline".into()],
            primary: Some(0),
            expires_in: Some(Duration::from_secs(300)),
        }
    }

    /// Set `SEMWRIGHT_CARD_PICTURES` to a folder to keep the pictures.
    #[test]
    fn a_card_is_drawn_whole_at_every_scale_and_theme() {
        let Ok(mut fonts) = Fonts::new() else {
            return;
        };
        for (name, appearance, scale) in [
            ("light", Appearance::Light, 1.0),
            ("dark", Appearance::Dark, 2.0),
            ("light-150", Appearance::Light, 1.5),
        ] {
            let mut card = Card::new(1, sample(), 2);
            card.arrange(&mut fonts, scale, (1920, 1080));
            let theme = Theme::of(appearance);
            let picture = render(&card, &mut fonts, &theme, None, true, Instant::now()).unwrap();
            assert!(picture.pixels().iter().all(|pixel| pixel.alpha() == 255));
            // Every button is inside the footer, and its fill was drawn.
            for rect in &card.button_rects {
                assert!(rect.top > card.footer_top && rect.bottom < card.size.1);
            }
            let accent = theme.accent;
            assert!(picture.pixels().iter().any(|pixel| {
                (pixel.red(), pixel.green(), pixel.blue()) == (accent.0, accent.1, accent.2)
            }));
            if let Some(folder) = std::env::var_os("SEMWRIGHT_CARD_PICTURES") {
                let path = std::path::Path::new(&folder).join(format!("{name}.png"));
                let file = std::fs::File::create(path).unwrap();
                let mut encoder = png::Encoder::new(file, picture.width(), picture.height());
                encoder.set_color(png::ColorType::Rgba);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(picture.data())
                    .unwrap();
            }
        }
    }

    #[test]
    fn long_text_scrolls_instead_of_leaving_the_screen() {
        let Ok(mut fonts) = Fonts::new() else {
            return;
        };
        let content = CardContent {
            details: "one line of the request\n".repeat(200),
            ..sample()
        };
        let mut card = Card::new(1, content, 0);
        card.arrange(&mut fonts, 1.0, (1280, 720));
        assert!(card.size.1 <= 720);
        assert!(card.body_height > card.body_rect.height());
        assert!(card.scroll_by(1));
        assert!(!card.scroll_by(-5) || card.scroll == 0);
    }

    #[test]
    fn icons_need_matching_data() {
        assert!(IconImage::from_rgba(2, 2, &[0; 16]).is_some());
        assert!(IconImage::from_rgba(2, 2, &[0; 15]).is_none());
        assert!(IconImage::from_rgba(0, 0, &[]).is_none());
        assert!(IconImage::from_rgba(5000, 1, &[0; 20000]).is_none());
    }
}
