//! Simple control detection: is a piece of recognized text enclosed by a rectangle?
//!
//! Buttons, tabs and input fields usually draw a border or a filled background around their
//! label. Starting from the text box, the detector walks outward on each side until it meets a
//! line of pixels that clearly differs from the background right around the text. If all four
//! sides close within a short distance and the found box edges are straight, the text is
//! reported as `button_like` with the enclosing box. This is a heuristic: it says "looks like
//! a control", never "is a control".
use crate::{Rect, raster::Raster};

/// Luma difference that counts as "not background" on a light or mid-tone background.
const CONTRAST: i16 = 24;
/// Floor for dark backgrounds. Dark themes draw controls as a fill or border only 10-20 luma
/// steps away from the panel (Blender, VS Code, Windows dark mode), so a fixed 24 finds none.
const DARK_CONTRAST: i16 = 8;

/// Contrast threshold for a background luma: fixed on light backgrounds, proportional below
/// mid-gray where the eye (and the theme designer) uses smaller steps.
fn contrast_for(bg: u8) -> i16 {
    if bg >= 128 {
        CONTRAST
    } else {
        (bg as i16 / 8 + 4).clamp(DARK_CONTRAST, CONTRAST)
    }
}
/// Share of a scan line that must differ from the background to be an edge.
const EDGE_SHARE: f64 = 0.85;
/// Share of the full box edge that must differ for the box to count as a rectangle.
const RECT_SHARE: f64 = 0.7;
/// Share of the ring around the text that must match the background.
const RING_SHARE: f64 = 0.7;

fn share(raster: &Raster, points: impl Iterator<Item = (i64, i64)>, bg: u8) -> Option<f64> {
    let contrast = contrast_for(bg);
    let (mut total, mut differ) = (0usize, 0usize);
    for (x, y) in points {
        if x < 0 || y < 0 || x >= raster.width as i64 || y >= raster.height as i64 {
            return None;
        }
        total += 1;
        if (raster.get(x as u32, y as u32) as i16 - bg as i16).abs() > contrast {
            differ += 1;
        }
    }
    (total > 0).then(|| differ as f64 / total as f64)
}

fn ring(l: i64, t: i64, r: i64, b: i64) -> Vec<(i64, i64)> {
    let mut points = Vec::new();
    for x in l..=r {
        points.push((x, t));
        points.push((x, b));
    }
    for y in t + 1..b {
        points.push((l, y));
        points.push((r, y));
    }
    points
}

/// Returns the rectangle enclosing `text`, if one is found close around it.
pub fn find_enclosing_box(raster: &Raster, text: &Rect) -> Option<Rect> {
    let l = text.x.floor() as i64;
    let t = text.y.floor() as i64;
    let r = text.right().ceil() as i64 - 1;
    let b = text.bottom().ceil() as i64 - 1;
    let height = (b - t + 1).max(1);
    // Background right around the glyphs, sampled 2 px outside the text box.
    let ring_points: Vec<(i64, i64)> = ring(l - 2, t - 2, r + 2, b + 2)
        .into_iter()
        .filter(|(x, y)| {
            *x >= 0 && *y >= 0 && *x < raster.width as i64 && *y < raster.height as i64
        })
        .collect();
    if ring_points.len() < 8 {
        return None;
    }
    let mut values: Vec<u8> = ring_points
        .iter()
        .map(|(x, y)| raster.get(*x as u32, *y as u32))
        .collect();
    values.sort_unstable();
    let bg = values[values.len() / 2];
    let contrast = contrast_for(bg);
    let uniform = values
        .iter()
        .filter(|v| (**v as i16 - bg as i16).abs() <= contrast)
        .count() as f64
        / values.len() as f64;
    if uniform < RING_SHARE {
        return None;
    }
    let vertical_reach = (height * 8 / 5).clamp(6, 48);
    let horizontal_reach = (height * 3).clamp(8, 96);
    let edge = |reach: i64, line: &dyn Fn(i64) -> Vec<(i64, i64)>| -> Option<i64> {
        (3..=reach)
            .find(|d| share(raster, line(*d).into_iter(), bg).is_some_and(|s| s >= EDGE_SHARE))
    };
    let top = edge(vertical_reach, &|d| (l..=r).map(|x| (x, t - d)).collect())?;
    let bottom = edge(vertical_reach, &|d| (l..=r).map(|x| (x, b + d)).collect())?;
    let left = edge(horizontal_reach, &|d| (t..=b).map(|y| (l - d, y)).collect())?;
    let right = edge(horizontal_reach, &|d| (t..=b).map(|y| (r + d, y)).collect())?;
    let (bl, bt, br, bb) = (l - left, t - top, r + right, b + bottom);
    // The edges must run the whole length of the box; a lone horizontal rule or a table
    // separator only closes one or two sides.
    let full = [
        share(raster, (bl..=br).map(|x| (x, bt)), bg),
        share(raster, (bl..=br).map(|x| (x, bb)), bg),
        share(raster, (bt..=bb).map(|y| (bl, y)), bg),
        share(raster, (bt..=bb).map(|y| (br, y)), bg),
    ];
    if !full.iter().all(|s| s.is_some_and(|s| s >= RECT_SHARE)) {
        return None;
    }
    let width = (br - bl + 1) as f64;
    let box_height = (bb - bt + 1) as f64;
    if width >= raster.width as f64 * 0.9 || box_height >= raster.height as f64 * 0.9 {
        return None;
    }
    Some(Rect::new(bl as f64, bt as f64, width, box_height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(width: u32, height: u32, value: u8) -> Raster {
        Raster::new(width, height, vec![value; (width * height) as usize]).unwrap()
    }

    fn fill(r: &mut Raster, l: u32, t: u32, w: u32, h: u32, value: u8) {
        for y in t..t + h {
            for x in l..l + w {
                r.luma[(y * r.width + x) as usize] = value;
            }
        }
    }

    fn outline(r: &mut Raster, l: u32, t: u32, w: u32, h: u32, value: u8) {
        fill(r, l, t, w, 1, value);
        fill(r, l, t + h - 1, w, 1, value);
        fill(r, l, t, 1, h, value);
        fill(r, l + w - 1, t, 1, h, value);
    }

    /// Fake glyphs: dark vertical strokes inside the text box.
    fn glyphs(r: &mut Raster, text: &Rect) {
        let mut x = text.x as u32;
        while x + 2 < text.right() as u32 {
            fill(r, x, text.y as u32, 2, text.height as u32, 20);
            x += 6;
        }
    }

    #[test]
    fn bordered_button_is_detected() {
        let mut r = canvas(200, 100, 240);
        outline(&mut r, 50, 30, 80, 30, 120);
        let text = Rect::new(70.0, 38.0, 40.0, 14.0);
        glyphs(&mut r, &text);
        let found = find_enclosing_box(&r, &text).unwrap();
        assert_eq!(found, Rect::new(50.0, 30.0, 80.0, 30.0));
    }

    #[test]
    fn filled_button_on_a_different_background_is_detected() {
        let mut r = canvas(200, 100, 250);
        fill(&mut r, 40, 20, 100, 36, 60);
        let text = Rect::new(66.0, 31.0, 48.0, 14.0);
        let mut x = 66;
        while x < 112 {
            fill(&mut r, x, 31, 2, 14, 250);
            x += 6;
        }
        // A filled box is closed by the first pixel outside the fill: allow 1 px either way.
        let found = find_enclosing_box(&r, &text).unwrap();
        for (got, want) in [
            (found.x, 40.0),
            (found.y, 20.0),
            (found.width, 100.0),
            (found.height, 36.0),
        ] {
            assert!((got - want).abs() <= 2.0, "{found:?}");
        }
    }

    #[test]
    fn plain_label_and_horizontal_rule_are_not_buttons() {
        let mut r = canvas(300, 120, 240);
        let text = Rect::new(60.0, 40.0, 40.0, 14.0);
        glyphs(&mut r, &text);
        assert_eq!(find_enclosing_box(&r, &text), None);
        // A separator line under the label closes only one side.
        fill(&mut r, 0, 60, 300, 1, 100);
        assert_eq!(find_enclosing_box(&r, &text), None);
    }

    #[test]
    fn dark_theme_button_with_a_subtle_fill_is_detected() {
        // Blender / Windows dark mode: panel 48, button fill 61, border 71, light label.
        let mut r = canvas(240, 100, 48);
        fill(&mut r, 60, 30, 90, 26, 61);
        outline(&mut r, 60, 30, 90, 26, 71);
        let text = Rect::new(84.0, 37.0, 42.0, 12.0);
        let mut x = 84;
        while x < 124 {
            fill(&mut r, x, 37, 2, 12, 220);
            x += 6;
        }
        let found = find_enclosing_box(&r, &text).unwrap();
        for (got, want) in [
            (found.x, 60.0),
            (found.y, 30.0),
            (found.width, 90.0),
            (found.height, 26.0),
        ] {
            assert!((got - want).abs() <= 2.0, "{found:?}");
        }
        // The same label straight on the dark panel is not a button.
        let mut plain = canvas(240, 100, 48);
        let mut x = 84;
        while x < 124 {
            fill(&mut plain, x, 37, 2, 12, 220);
            x += 6;
        }
        assert_eq!(find_enclosing_box(&plain, &text), None);
    }

    #[test]
    fn text_touching_the_image_edge_is_not_boxed() {
        let mut r = canvas(100, 40, 240);
        let text = Rect::new(0.0, 0.0, 30.0, 14.0);
        glyphs(&mut r, &text);
        assert_eq!(find_enclosing_box(&r, &text), None);
    }
}
