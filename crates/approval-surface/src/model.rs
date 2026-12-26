//! The card being shown and its current picture, for any window layer.
use crate::{
    Appearance, CardContent, IconImage,
    card::{ARMING_DELAY, Card},
    draw::render,
    text::Fonts,
    theme::{System, Theme},
};
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

pub(crate) struct Model {
    fonts: Fonts,
    appearance: Appearance,
    pub card: Option<Card>,
    icon: Option<IconImage>,
    /// The picture last drawn.
    pub frame: Option<Pixmap>,
    /// When this layout was first painted, only for how the buttons look.
    painted: Option<Instant>,
    drawn_armed: bool,
    drawn_seconds: Option<u128>,
}

impl Model {
    pub fn new(fonts: Fonts) -> Self {
        Self {
            fonts,
            appearance: Appearance::default(),
            card: None,
            icon: None,
            frame: None,
            painted: None,
            drawn_armed: false,
            drawn_seconds: None,
        }
    }

    pub fn show(&mut self, id: u64, content: CardContent, waiting: usize) {
        self.card = Some(Card::new(id, content, waiting));
        self.icon = None;
    }

    /// Whether card `id` is the one shown.
    pub fn shows(&self, id: u64) -> bool {
        self.card.as_ref().is_some_and(|card| card.id == id)
    }

    pub fn set_waiting(&mut self, id: u64, waiting: usize) {
        if let Some(card) = self.card.as_mut().filter(|card| card.id == id) {
            card.waiting = waiting;
        }
    }

    pub fn set_icon(&mut self, id: u64, icon: IconImage) {
        if self.shows(id) {
            self.icon = Some(icon);
        }
    }

    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
    }

    pub fn hide(&mut self) {
        self.card = None;
        self.icon = None;
        self.frame = None;
        self.painted = None;
    }

    /// Whether a card has been drawn since the last [`Self::hide`].
    pub fn visible(&self) -> bool {
        self.painted.is_some()
    }

    /// Lay the card out again and return its size. Its buttons wait again.
    pub fn arrange(&mut self, scale: f32, room: (i32, i32)) -> Option<(i32, i32)> {
        let card = self.card.as_mut()?;
        card.arrange(&mut self.fonts, scale, room);
        self.painted = Some(Instant::now());
        Some(card.size)
    }

    fn armed_look(&self) -> bool {
        self.painted.is_some_and(|at| at.elapsed() >= ARMING_DELAY)
    }

    fn seconds_left(&self, now: Instant) -> Option<u128> {
        let left = self.card.as_ref()?.time_left(now)?;
        Some(left.as_millis().div_ceil(1000))
    }

    pub fn draw(&mut self) {
        let now = Instant::now();
        self.drawn_armed = self.armed_look();
        self.drawn_seconds = self.seconds_left(now);
        let theme = Theme::of(System::HERE, self.appearance);
        self.frame = self.card.as_ref().and_then(|card| {
            render(
                card,
                &mut self.fonts,
                &theme,
                self.icon.as_ref(),
                self.drawn_armed,
                now,
            )
        });
    }

    /// Whether time alone made the picture out of date: the buttons armed or a second passed.
    pub fn outdated(&self) -> bool {
        self.visible()
            && (self.drawn_armed != self.armed_look()
                || self.drawn_seconds != self.seconds_left(Instant::now()))
    }

    /// How long until [`Self::outdated`] can become true.
    pub fn next_change(&self) -> Option<Duration> {
        let card = self.card.as_ref()?;
        let painted = self.painted?;
        let arming = (!self.drawn_armed).then(|| ARMING_DELAY.saturating_sub(painted.elapsed()));
        let second = card.time_left(Instant::now()).and_then(|left| {
            (!left.is_zero()).then(|| Duration::from_nanos(left.subsec_nanos().into()))
        });
        // A little late rather than a little early, which would only wait again.
        arming
            .into_iter()
            .chain(second)
            .min()
            .map(|wait| wait + Duration::from_millis(5))
    }
}
