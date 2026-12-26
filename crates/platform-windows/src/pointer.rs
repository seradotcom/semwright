//! Where Semwright left the pointer.
//!
//! `pointer.click` presses wherever the pointer is. The person shares that pointer: they can move
//! it, or answer a question with it, between the agent placing it and the click. So each session's
//! last place is remembered, and a click anywhere else is refused.
use semwright_platform_windows_sys::{input, window};
use semwright_types::{Error, ErrorCode, Result};
use std::{sync::Mutex, time::Duration};

type Point = (i32, i32);

/// How often, and how many times, to look for the pointer after a relative move. Windows moves it
/// shortly after the input is sent, and may scale the distance.
const SETTLE_STEP: Duration = Duration::from_millis(10);
const SETTLE_LOOKS: u32 = 10;

/// The session that placed the pointer last, and where. `None` after an action that failed
/// halfway or gave the pointer back to the person.
#[derive(Default)]
pub(crate) struct PointerPlace(Mutex<Option<(String, Point)>>);

impl PointerPlace {
    pub fn set(&self, session: &str, place: Option<Point>) -> Result<()> {
        *self
            .0
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Pointer place lock poisoned"))? =
            place.map(|point| (session.to_owned(), point));
        Ok(())
    }

    /// Refuse unless the pointer is where `session` left it.
    pub fn check(&self, session: &str, now: Point) -> Result<()> {
        let place = self
            .0
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Pointer place lock poisoned"))?;
        if place
            .as_ref()
            .is_some_and(|(owner, point)| owner == session && *point == now)
        {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::StaleReference,
            "The pointer is not where this session left it, so nothing was clicked; use pointer.click_at, which carries its position",
        ))
    }

    /// Move the pointer by a distance and remember where it ends.
    pub async fn move_by(&self, session: &str, dx: i32, dy: i32) -> Result<()> {
        self.set(session, None)?;
        let before = position()?;
        input::mouse_move_relative(dx, dy)?;
        let mut last = before;
        for _ in 0..SETTLE_LOOKS {
            tokio::time::sleep(SETTLE_STEP).await;
            let now = position()?;
            if now == last && now != before {
                break;
            }
            last = now;
        }
        self.set(session, Some(last))
    }
}

/// The pointer's place in physical pixels, whatever the calling thread's DPI awareness.
pub(crate) fn position() -> Result<Point> {
    let _physical = window::PhysicalPixelScope::enter();
    input::cursor_position()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_needs_the_pointer_where_its_own_session_left_it() {
        let place = PointerPlace::default();
        let refused = |session: &str, now| place.check(session, now).unwrap_err().code;
        assert_eq!(refused("a", (5, 5)), ErrorCode::StaleReference);
        place.set("a", Some((5, 5))).unwrap();
        assert!(place.check("a", (5, 5)).is_ok());
        assert_eq!(refused("a", (6, 5)), ErrorCode::StaleReference);
        assert_eq!(refused("b", (5, 5)), ErrorCode::StaleReference);
        place.set("a", None).unwrap();
        assert_eq!(refused("a", (5, 5)), ErrorCode::StaleReference);
    }

    #[tokio::test]
    #[ignore = "moves the real pointer; requires a disposable Windows desktop"]
    async fn a_relative_move_is_remembered_until_something_else_moves_the_pointer() {
        let place = PointerPlace::default();
        {
            let _physical = window::PhysicalPixelScope::enter();
            input::place_cursor(200, 200).unwrap();
        }
        assert!(place.check("a", position().unwrap()).is_err());
        place.move_by("a", 17, 9).await.unwrap();
        let moved = position().unwrap();
        assert_ne!(moved, (200, 200));
        place.check("a", moved).unwrap();
        {
            let _physical = window::PhysicalPixelScope::enter();
            input::place_cursor(moved.0 + 1, moved.1).unwrap();
        }
        assert!(place.check("a", position().unwrap()).is_err());
    }
}
