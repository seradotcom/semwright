//! Semwright's mark as a Windows icon: the notification area, the permissions window and its
//! taskbar button. Drawn from the shapes of `docs/assets/semwright-mark.svg` at the size asked
//! for, so it is sharp at every scale. The badges are the ones the status icon has elsewhere.
use super::*;
use windows_sys::Win32::UI::WindowsAndMessaging::CreateIconFromResourceEx;

type Color = [u8; 3];
const BLUE: Color = [0x23, 0x4e, 0xa2];
const CREAM: Color = [0xfa, 0xf7, 0xef];
const WORKING: Color = [0x2e, 0xa0, 0x5b];
const WAITING: Color = [0xf0, 0x9a, 0x1a];
const PAUSED: Color = [0x6b, 0x72, 0x80];
/// Points looked at along each side of a pixel.
const SAMPLES: i32 = 8;
/// The icon format version `CreateIconFromResourceEx` documents.
const ICON_VERSION: u32 = 0x0003_0000;

/// Whether a point, in the mark's 40 units a side, lies on the letter.
fn on_figure(x: f32, y: f32) -> bool {
    let bar = |left: f32, top: f32, right: f32, bottom: f32| {
        (left..=right).contains(&x) && (top..=bottom).contains(&y)
    };
    let bend = |cx: f32, cy: f32, radius: f32| ((x - cx).hypot(y - cy) - radius).abs() <= 1.5;
    bar(14.0, 9.5, 29.5, 12.5)
        || bar(14.0, 19.5, 26.0, 22.5)
        || bar(9.5, 27.5, 26.0, 30.5)
        || bar(26.5, 5.5, 29.5, 16.5)
        || bar(9.5, 23.5, 12.5, 34.5)
        || (x <= 14.0 && bend(14.0, 16.0, 5.0))
        || (x >= 26.0 && bend(26.0, 25.0, 4.0))
}

/// Whether a point lies on the rounded square behind the letter.
fn on_square(x: f32, y: f32) -> bool {
    let past = |value: f32| (11.0 - value).max(value - 29.0).max(0.0);
    past(x).hypot(past(y)) <= 11.0
}

/// The color at a point, or `None` where the icon is clear.
fn color_at(x: f32, y: f32, indicator: Indicator) -> Option<Color> {
    let badge = match indicator {
        Indicator::Idle => None,
        Indicator::Working => Some((7.0, WORKING)),
        Indicator::Waiting => Some((10.0, WAITING)),
        Indicator::Paused => Some((10.0, PAUSED)),
    };
    if let Some((radius, color)) = badge {
        let (dx, dy) = (x - (39.0 - radius), y - (39.0 - radius));
        let away = dx.hypot(dy);
        if away <= radius {
            let bars = indicator == Indicator::Paused
                && dy.abs() <= 5.0
                && ((-4.0..=-1.0).contains(&dx) || (1.0..=4.0).contains(&dx));
            return Some(if bars { CREAM } else { color });
        }
        // A clear ring keeps the badge apart from the figure behind it.
        if away <= radius + 2.0 {
            return None;
        }
    }
    if on_figure(x, y) {
        Some(CREAM)
    } else {
        on_square(x, y).then_some(BLUE)
    }
}

/// The mark as rows of blue, green, red and opacity, from the bottom row up.
fn pixels(size: i32, indicator: Indicator) -> Vec<u8> {
    let unit = 40.0 / (size * SAMPLES) as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for row in (0..size).rev() {
        for column in 0..size {
            let (mut sum, mut covered) = ([0u32; 3], 0u32);
            for sample in 0..SAMPLES * SAMPLES {
                let at = |pixel: i32, step: i32| ((pixel * SAMPLES + step) as f32 + 0.5) * unit;
                let (x, y) = (at(column, sample % SAMPLES), at(row, sample / SAMPLES));
                if let Some(color) = color_at(x, y, indicator) {
                    covered += 1;
                    for (total, part) in sum.iter_mut().zip(color) {
                        *total += u32::from(part);
                    }
                }
            }
            let [red, green, blue] = sum.map(|total| (total / covered.max(1)) as u8);
            let opacity = (covered * 255 / (SAMPLES * SAMPLES) as u32) as u8;
            out.extend([blue, green, red, opacity]);
        }
    }
    out
}

/// The mark, `size` pixels wide, with what Semwright is doing on it.
pub(super) fn mark_icon(size: i32, indicator: Indicator) -> Option<Icon> {
    if !(8..=256).contains(&size) {
        return None;
    }
    // An icon resource: a bitmap header whose height counts the colors and the mask, the
    // colors, then the mask. The mask is empty because the colors carry their opacity.
    let mut image = Vec::new();
    for field in [
        40,
        size as u32,
        2 * size as u32,
        1 | 32 << 16,
        0,
        0,
        0,
        0,
        0,
        0,
    ] {
        image.extend(field.to_le_bytes());
    }
    image.extend(pixels(size, indicator));
    image.resize(image.len() + ((size + 31) / 32 * 4 * size) as usize, 0);
    // SAFETY: a complete icon image of the stated length, copied by the call.
    let icon = unsafe {
        CreateIconFromResourceEx(
            image.as_ptr(),
            image.len() as u32,
            1,
            ICON_VERSION,
            size,
            size,
            0,
        )
    };
    Icon::owned(icon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_the_mark_and_every_state_looks_different() {
        let all = [
            Indicator::Idle,
            Indicator::Working,
            Indicator::Waiting,
            Indicator::Paused,
        ];
        for size in [16, 20, 24, 32, 48] {
            let drawn = all.map(|indicator| pixels(size, indicator));
            for (index, one) in drawn.iter().enumerate() {
                assert_eq!(one.len(), (size * size * 4) as usize);
                // A clear corner, and solid blue above the letter.
                assert_eq!(one[one.len() - 4 * size as usize + 3], 0);
                let top = (size - 1 - size / 16) * size + size / 2;
                let pixel = &one[4 * top as usize..][..4];
                assert_eq!(pixel, [BLUE[2], BLUE[1], BLUE[0], 255]);
                assert!(!drawn[..index].contains(one));
            }
            for indicator in all {
                assert!(mark_icon(size, indicator).is_some());
            }
        }
        assert!(mark_icon(0, Indicator::Idle).is_none());
    }
}
