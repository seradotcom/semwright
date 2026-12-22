//! Where everything on the card goes, and which clicks count. No system calls here: the window
//! layers feed it clicks and draw what it says.
use crate::{
    CardContent,
    text::{Fonts, Style},
};
use std::time::{Duration, Instant};

/// How long a card must have been on screen before a press on it counts.
pub(crate) const ARMING_DELAY: Duration = Duration::from_millis(700);
/// The time left stands out from here on.
pub(crate) const LAST_CALL: Duration = Duration::from_secs(30);

// Layout in pixels at normal scale.
const CARD_WIDTH: i32 = 440;
const MARGIN: i32 = 16;
pub(crate) const PADDING: i32 = 20;
pub(crate) const MARK: i32 = 16;
pub(crate) const STRIPE: i32 = 3;
pub(crate) const ICON: i32 = 40;
const ICON_GAP: i32 = 14;
pub(crate) const DETAILS_INSET: i32 = 8;
const GAP: i32 = 8;
const BUTTON_HEIGHT: i32 = 32;
const BUTTON_PADDING: i32 = 14;
const WHEEL_STEP: i32 = 48;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn contains(&self, point: Point) -> bool {
        (self.left..self.right).contains(&point.x) && (self.top..self.bottom).contains(&point.y)
    }
    pub fn inset(self, by: i32) -> Self {
        Self::new(
            self.left + by,
            self.top + by,
            self.right - by,
            self.bottom - by,
        )
    }
    pub fn moved(self, x: i32, y: i32) -> Self {
        Self::new(x, y, x + self.width(), y + self.height())
    }
}

/// `size` in the center of `work`; the top-left corner wins if it does not fit.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn centered(size: (i32, i32), work: Rect) -> Point {
    let x = work.left + (work.width() - size.0) / 2;
    let y = work.top + (work.height() - size.1) / 2;
    inside(size, Point { x, y }, work)
}

/// The corner nearest to `origin` that keeps `size` inside `work`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn inside(size: (i32, i32), origin: Point, work: Rect) -> Point {
    Point {
        x: origin.x.min(work.right - size.0).max(work.left),
        y: origin.y.min(work.bottom - size.1).max(work.top),
    }
}

/// A left-button event from the window layer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Click {
    /// When it happened, on the clock the layer also passes to [`Card::shown`].
    pub at: Duration,
    /// Whether the layer accepts it as a person's, as far as its system can tell.
    pub person: bool,
    /// Where, from the card's top-left corner.
    pub point: Point,
}

/// One block of the card's body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Part {
    Lead,
    Warning,
    Notes,
    /// Opens and closes the details. It works like a button, so only a person can press it.
    Toggle,
    Details,
}

/// What a finished click did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Press {
    Button(usize),
    Toggle,
}

pub(crate) struct Card {
    pub id: u64,
    pub content: CardContent,
    pub waiting: usize,
    pub scale: f32,
    pub size: (i32, i32),
    pub button_rects: Vec<Rect>,
    pub heading_rect: Rect,
    /// The part of the card that scrolls when it does not fit.
    pub body_rect: Rect,
    /// What the body holds, positioned from its top before scrolling.
    pub parts: Vec<(Part, Rect)>,
    pub body_height: i32,
    pub scroll: i32,
    pub footer_top: i32,
    pub pressed: Option<Press>,
    /// The button under the mouse, only for how it looks.
    pub hover: Option<Press>,
    /// While the person drags the card: where on it they hold it.
    pub grip: Option<Point>,
    created: Instant,
    /// When this layout was first on screen. `None` until then, so its buttons arm only once
    /// the person could see them.
    shown_at: Option<Duration>,
}

impl Card {
    pub fn new(id: u64, content: CardContent, waiting: usize) -> Self {
        debug_assert!(
            content.expires_in.is_none()
                || content
                    .decline
                    .is_some_and(|index| index < content.buttons.len()),
            "a card that runs out has to name the button that shows the time"
        );
        Self {
            id,
            content,
            waiting,
            scale: 1.0,
            size: (0, 0),
            button_rects: Vec::new(),
            heading_rect: Rect::default(),
            body_rect: Rect::default(),
            parts: Vec::new(),
            body_height: 0,
            scroll: 0,
            footer_top: 0,
            pressed: None,
            hover: None,
            grip: None,
            created: Instant::now(),
            shown_at: None,
        }
    }

    pub fn px(&self, value: i32) -> i32 {
        px(value, self.scale)
    }

    /// Lay the card out for a screen area of `room`. Its buttons wait again afterwards, because
    /// they may have moved under the mouse.
    pub fn arrange(&mut self, fonts: &mut Fonts, scale: f32, room: (i32, i32)) {
        self.scale = scale;
        let px = |value| px(value, scale);
        let (padding, gap) = (px(PADDING), px(GAP));
        let width = px(CARD_WIDTH).min(room.0 - 2 * px(MARGIN)).max(px(200));
        let inner = width - 2 * padding;
        let beside = if self.content.program.is_some() {
            px(ICON + ICON_GAP)
        } else {
            0
        };
        let widths: Vec<i32> = self
            .content
            .buttons
            .iter()
            .enumerate()
            .map(|(index, label)| {
                // Room for the time from the start, so nothing moves as it runs.
                let time = self.time_label(index, self.content.expires_in);
                let time = time.map_or(0, |time| time_width(fonts, &time, scale));
                fonts.measure_line(label, Style::Text, scale).0 + time + 2 * px(BUTTON_PADDING)
            })
            .collect();
        let caption = fonts.measure_line("Semwright", Style::Small, scale).1;
        let text = inner - beside;
        let heading = fonts
            .measure(&self.content.heading, Style::Title, text, scale)
            .1;
        let (parts, body_height) = body_parts(fonts, &self.content, text, scale);

        let heading_top = px(STRIPE + 14) + caption.max(px(MARK)) + px(12);
        let body_top = heading_top + heading + px(4);
        let button_height = px(BUTTON_HEIGHT);
        let placed = arrange_buttons(&widths, inner, gap);
        let rows = placed.last().map_or(0, |(row, _, _)| row + 1);
        let footer = 2 * px(14) + rows * button_height + (rows - 1).max(0) * gap;
        let below = px(12) + footer;
        let body_visible = body_height.min((room.1 * 17 / 20 - body_top - below).max(px(48)));
        // Never shorter than the icon beside the text.
        let content =
            (body_top + body_visible).max(heading_top + if beside > 0 { px(ICON) } else { 0 });
        // Wayland takes only pictures whose sides are whole multiples of the scale.
        let grid = scale.ceil() as i32;
        let height = (content + below + grid - 1) / grid * grid;
        self.size = (width, height);
        self.heading_rect = Rect::new(
            padding + beside,
            heading_top,
            width - padding,
            heading_top + heading,
        );
        self.body_rect = Rect::new(
            padding + beside,
            body_top,
            width - padding,
            body_top + body_visible,
        );
        self.parts = parts;
        self.body_height = body_height;
        self.scroll = 0;
        self.footer_top = height - footer;
        let buttons_top = self.footer_top + px(14);
        self.button_rects = placed
            .iter()
            .map(|(row, left, button_width)| {
                let top = buttons_top + row * (button_height + gap);
                Rect::new(
                    padding + left,
                    top,
                    padding + left + button_width,
                    top + button_height,
                )
            })
            .collect();
        self.shown_at = None;
        self.pressed = None;
        self.hover = None;
        self.grip = None;
    }

    /// The layout is on screen since `at`.
    pub fn shown(&mut self, at: Duration) {
        self.shown_at.get_or_insert(at);
    }

    fn armed(&self, at: Duration) -> bool {
        self.shown_at
            .is_some_and(|since| at.checked_sub(since).is_some_and(|on| on >= ARMING_DELAY))
    }

    /// A body block's rectangle on the card, at the current scroll position.
    pub fn in_body(&self, rect: Rect) -> Rect {
        rect.moved(
            rect.left + self.body_rect.left,
            rect.top + self.body_rect.top - self.scroll,
        )
    }

    pub fn button_at(&self, point: Point) -> Option<Press> {
        if let Some(index) = self
            .button_rects
            .iter()
            .position(|rect| rect.contains(point))
        {
            return Some(Press::Button(index));
        }
        // Only where it is visible: the body can be scrolled.
        let toggle = self
            .parts
            .iter()
            .find(|(part, _)| *part == Part::Toggle)
            .map(|(_, rect)| self.in_body(*rect))?;
        (self.body_rect.contains(point) && toggle.contains(point)).then_some(Press::Toggle)
    }

    /// A press begins. It counts only if the card had been on screen long enough when the
    /// person pressed. A press anywhere but on a button, working or not yet, holds the card.
    pub fn press(&mut self, click: Click) {
        self.pressed = None;
        self.grip = None;
        if !click.person {
            return;
        }
        match self.button_at(click.point) {
            Some(target) if self.armed(click.at) => self.pressed = Some(target),
            Some(_) => {}
            None => self.grip = Some(click.point),
        }
    }

    /// The press ends: the button, if a person let go on the same one.
    pub fn release(&mut self, click: Click) -> Option<Press> {
        self.grip = None;
        let pressed = self.pressed.take()?;
        (click.person && self.button_at(click.point) == Some(pressed)).then_some(pressed)
    }

    /// Returns whether anything looks different.
    pub fn hover(&mut self, point: Option<Point>) -> bool {
        let target = point.and_then(|point| self.button_at(point));
        std::mem::replace(&mut self.hover, target) != target
    }

    /// Scroll by wheel steps, down when positive. Returns whether it moved.
    pub fn scroll_by(&mut self, steps: i32) -> bool {
        let limit = (self.body_height - self.body_rect.height()).max(0);
        let next = (self.scroll + steps * self.px(WHEEL_STEP)).clamp(0, limit);
        std::mem::replace(&mut self.scroll, next) != next
    }

    pub fn time_left(&self, now: Instant) -> Option<Duration> {
        let whole = self.content.expires_in?;
        Some(whole.saturating_sub(now.saturating_duration_since(self.created)))
    }

    /// The time to show after the label of button `index`.
    pub fn time_label(&self, index: usize, left: Option<Duration>) -> Option<String> {
        let left = left.filter(|_| self.content.decline == Some(index))?;
        // Rounded up, so it never says 0:00 while an answer still counts.
        let seconds = left.as_millis().div_ceil(1000);
        Some(format!("({}:{:02})", seconds / 60, seconds % 60))
    }
}

/// The space `time` and the gap before it take, the same for every time as long.
pub(crate) fn time_width(fonts: &mut Fonts, time: &str, scale: f32) -> i32 {
    let widest: String = time
        .chars()
        .map(|character| {
            if character.is_ascii_digit() {
                '0'
            } else {
                character
            }
        })
        .collect();
    fonts.measure_line(&widest, Style::Text, scale).0 + px(5, scale)
}

pub(crate) fn px(value: i32, scale: f32) -> i32 {
    (value as f32 * scale).round() as i32
}

/// Position the blocks of the card's body for `width`, and return them with their height.
fn body_parts(
    fonts: &mut Fonts,
    content: &CardContent,
    width: i32,
    scale: f32,
) -> (Vec<(Part, Rect)>, i32) {
    let px = |value| px(value, scale);
    let mut parts = Vec::new();
    let mut bottom = 0;
    let mut place = |part, (right, height): (i32, i32), space: i32| {
        let top = if bottom == 0 { 0 } else { bottom + px(space) };
        bottom = top + height;
        parts.push((part, Rect::new(0, top, right, bottom)));
    };
    if !content.lead.is_empty() {
        let height = fonts.measure(&content.lead, Style::Text, width, scale).1;
        place(Part::Lead, (width, height), 0);
    }
    if let Some(warning) = &content.warning {
        let (text, height) = fonts.measure_line(warning, Style::SmallBold, scale);
        place(
            Part::Warning,
            ((text + px(16)).min(width), height + px(8)),
            10,
        );
    }
    if !content.notes.is_empty() {
        let height = fonts.measure(&content.notes, Style::Small, width, scale).1;
        place(Part::Notes, (width, height), 10);
    }
    if !content.details.is_empty() {
        let (text, height) = fonts.measure_line(toggle_label(content), Style::Small, scale);
        place(Part::Toggle, (text + px(14), height + px(8)), 6);
        if content.details_open {
            let inset = px(DETAILS_INSET);
            let height = fonts
                .measure(&content.details, Style::Small, width - 2 * inset, scale)
                .1;
            place(Part::Details, (width, height + 2 * inset), 4);
        }
    }
    (parts, bottom)
}

pub(crate) fn toggle_label(content: &CardContent) -> &'static str {
    if content.details_open {
        "Hide details"
    } else {
        "Details"
    }
}

/// Where each button goes: its row, left edge and width. One row when every label fits,
/// otherwise rows of two, with a leading button of its own when the count is odd.
fn arrange_buttons(widths: &[i32], inner: i32, gap: i32) -> Vec<(i32, i32, i32)> {
    let row = |number: i32, widths: &[i32]| {
        let count = widths.len() as i32;
        let room = inner - gap * (count - 1).max(0);
        let share = room / count.max(1);
        let even = widths.iter().all(|width| *width <= share);
        let spare = (room - widths.iter().sum::<i32>()).max(0) / count.max(1);
        let mut left = 0;
        widths
            .iter()
            .enumerate()
            .map(|(index, natural)| {
                let width = if index as i32 == count - 1 {
                    inner - left
                } else if even {
                    share
                } else {
                    natural + spare
                };
                let placed = (number, left, width);
                left += width + gap;
                placed
            })
            .collect::<Vec<_>>()
    };
    if widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0) <= inner {
        return row(0, widths);
    }
    let (first, rest) = widths.split_at(widths.len() % 2);
    let mut placed = Vec::new();
    if !first.is_empty() {
        placed.extend(row(0, first));
    }
    for pair in rest.chunks(2) {
        // Two equal halves: a label too long for one is cut with an ellipsis when drawn.
        let half = (inner - gap) / 2;
        let number = placed.last().map_or(0, |(number, _, _)| number + 1);
        placed.extend(row(number, &[pair[0].min(half), pair[1].min(half)]));
    }
    placed
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const READY: Duration = Duration::from_secs(10);

    /// A card on screen since `READY - ARMING_DELAY`, with two buttons side by side.
    fn card() -> Card {
        let content = CardContent {
            buttons: vec!["Approve once".into(), "Decline".into()],
            details: "Command".into(),
            ..Default::default()
        };
        Card {
            size: (460, 200),
            button_rects: vec![Rect::new(100, 100, 180, 132), Rect::new(200, 100, 280, 132)],
            body_rect: Rect::new(20, 40, 400, 90),
            parts: vec![(Part::Toggle, Rect::new(0, 0, 80, 20))],
            shown_at: Some(READY - ARMING_DELAY),
            ..Card::new(1, content, 0)
        }
    }

    const APPROVE: Point = Point { x: 140, y: 115 };
    const DECLINE: Point = Point { x: 240, y: 115 };
    const HEADER: Point = Point { x: 10, y: 10 };
    const TOGGLE: Point = Point { x: 30, y: 45 };

    fn click(at: Duration, point: Point) -> Click {
        Click {
            at,
            person: true,
            point,
        }
    }

    #[test]
    fn a_press_counts_only_after_the_card_has_been_visible() {
        let mut early = card();
        early.press(click(READY - Duration::from_millis(1), APPROVE));
        // Releasing after the delay does not rescue a press made before it.
        assert_eq!(early.release(click(READY, APPROVE)), None);

        let mut armed = card();
        armed.press(click(READY, APPROVE));
        assert_eq!(armed.release(click(READY, APPROVE)), Some(Press::Button(0)));

        let mut unseen = card();
        unseen.shown_at = None;
        unseen.press(click(READY, APPROVE));
        assert_eq!(unseen.release(click(READY, APPROVE)), None);

        // A press made before this card was shown at all.
        let mut replaced = card();
        replaced.press(click(Duration::ZERO, APPROVE));
        assert_eq!(replaced.release(click(READY, APPROVE)), None);
    }

    #[test]
    fn only_a_person_presses_and_only_on_one_button() {
        let mut card = card();
        for (down, up) in [(false, true), (true, false), (false, false)] {
            card.press(Click {
                person: down,
                ..click(READY, APPROVE)
            });
            assert!(card.grip.is_none());
            let release = Click {
                person: up,
                ..click(READY, APPROVE)
            };
            assert_eq!(card.release(release), None);
        }
        for up in [APPROVE, HEADER, Point { x: -5, y: 115 }] {
            card.press(click(READY, DECLINE));
            assert_eq!(card.release(click(READY, up)), None);
        }
        card.press(click(READY, DECLINE));
        assert_eq!(card.release(click(READY, DECLINE)), Some(Press::Button(1)));
        // A second release answers nothing more.
        assert_eq!(card.release(click(READY, DECLINE)), None);
    }

    #[test]
    fn a_press_off_the_buttons_holds_the_card() {
        let mut card = card();
        card.press(click(READY, HEADER));
        assert_eq!(card.grip, Some(HEADER));
        assert_eq!(card.release(click(READY, APPROVE)), None);
        assert!(card.grip.is_none());
        // A button never drags, also while it is disabled.
        card.shown_at = None;
        card.press(click(READY, APPROVE));
        assert!(card.grip.is_none() && card.pressed.is_none());
    }

    #[test]
    fn the_details_line_is_pressed_only_where_it_is_visible() {
        let mut card = card();
        card.press(click(READY, TOGGLE));
        assert_eq!(card.release(click(READY, TOGGLE)), Some(Press::Toggle));
        card.scroll = 30;
        card.press(click(READY, TOGGLE));
        assert!(card.pressed.is_none() && card.grip.is_some());
    }

    #[test]
    fn cards_stay_on_the_screen() {
        let work = Rect::new(-1920, 0, 0, 1040);
        let size = (400, 200);
        assert_eq!(centered(size, work), Point { x: -1160, y: 420 });
        for (x, y, fits) in [
            (-1000, 10, (-1000, 10)),
            (-100, 1000, (-400, 840)),
            (-3000, -50, (-1920, 0)),
        ] {
            let placed = inside(size, Point { x, y }, work);
            assert_eq!((placed.x, placed.y), fits);
        }
        assert_eq!(centered((400, 2000), work).y, 0);
    }

    #[test]
    fn buttons_never_overlap() {
        assert_eq!(
            arrange_buttons(&[90, 60], 380, 8),
            [(0, 0, 186), (0, 194, 186)]
        );
        for widths in [
            vec![90, 180, 60],
            vec![110, 160, 190, 70],
            vec![200, 200, 70],
        ] {
            let placed = arrange_buttons(&widths, 380, 8);
            assert_eq!(placed.len(), widths.len());
            assert!(
                placed
                    .iter()
                    .all(|(_, left, width)| *width > 0 && left + width <= 380)
            );
            for pair in placed.windows(2) {
                assert!(pair[1].0 > pair[0].0 || pair[1].1 >= pair[0].1 + pair[0].2 + 8);
            }
        }
        assert!(arrange_buttons(&[], 380, 8).is_empty());
    }
}
