//! End-to-end check against a real Tesseract install. The fixture is a 640x260 screenshot of
//! `fixtures/dialog.html` (Chromium, device scale 1) with two bordered buttons and one filled,
//! light-on-dark button. Skipped when Tesseract is not installed.
use semwright_screen_text::{ReadOptions, build_elements, raster::Raster, tesseract};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Test-only lookup; the broker itself never searches `PATH` and runs only an owner-pinned path.
fn installed_tesseract() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("tesseract"))
        .find(|candidate| candidate.is_file())
}

async fn read(options: ReadOptions) -> Option<Value> {
    read_fixture("dialog.png", options).await
}

async fn read_fixture(name: &str, options: ReadOptions) -> Option<Value> {
    let Some(program) = installed_tesseract() else {
        eprintln!("tesseract not installed; skipping");
        return None;
    };
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let raster = Raster::from_png_file(&fixture).unwrap();
    let recognition = tesseract::recognize(&program, &raster, &[], Duration::from_secs(60))
        .await
        .unwrap();
    Some(build_elements(&recognition, Some(&raster), &options))
}

/// Button boxes measured in the browser: Save as, Export, Cancel.
const BUTTONS: [(&str, f64, f64, f64, f64); 3] = [
    ("Save as", 300.0, 200.0, 79.0, 27.0),
    ("Export", 390.0, 201.0, 67.6, 25.0),
    ("Cancel", 468.5, 200.0, 72.5, 27.0),
];

#[tokio::test]
async fn buttons_are_found_by_name_with_centers_inside_them() {
    for (name, x, y, w, h) in BUTTONS {
        let options = ReadOptions {
            query: Some(name.into()),
            match_mode: semwright_screen_text::MatchMode::Exact,
            ..Default::default()
        };
        let Some(out) = read(options).await else {
            return;
        };
        let first = &out["elements"][0];
        assert_eq!(first["name"], name, "{out:#}");
        let cx = first["center"]["x"].as_f64().unwrap();
        let cy = first["center"]["y"].as_f64().unwrap();
        assert!(
            cx > x && cx < x + w && cy > y && cy < y + h,
            "{name}: {first:#}"
        );
        assert!(first["confidence"].as_f64().unwrap() > 0.6);
        assert_eq!(first["confidence_source"], "engine");
    }
}

#[tokio::test]
async fn bordered_buttons_are_marked_button_like() {
    let Some(out) = read(ReadOptions::default()).await else {
        return;
    };
    let by_name = |name: &str| {
        out["elements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing: {out:#}"))
    };
    for name in ["Save as", "Cancel", "Export"] {
        assert_eq!(by_name(name)["kind"], "button_like", "{name}");
    }
    assert_eq!(by_name("Export project settings")["kind"], "text");
    assert_eq!(out["engine"], "tesseract");
    assert_eq!(out["provenance"], json!("ocr"));
}

/// `fixtures/dark-panel.html` (Chromium, device scale 1): a Blender-like dark properties panel
/// with three buttons whose fill and border are only 13-23 luma steps from the panel.
const DARK_BUTTONS: [(&str, f64, f64, f64, f64); 3] = [
    ("Apply", 360.0, 30.0, 63.9, 24.0),
    ("Cancel", 431.9, 30.0, 70.7, 24.0),
    ("Render", 510.5, 30.0, 72.7, 24.0),
];

#[tokio::test]
async fn dark_theme_buttons_are_marked_button_like() {
    let Some(out) = read_fixture("dark-panel.png", ReadOptions::default()).await else {
        return;
    };
    let elements = out["elements"].as_array().unwrap();
    for (name, x, y, w, h) in DARK_BUTTONS {
        let element = elements
            .iter()
            .find(|e| e["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing: {out:#}"));
        assert_eq!(element["kind"], "button_like", "{name}: {element:#}");
        let cx = element["center"]["x"].as_f64().unwrap();
        let cy = element["center"]["y"].as_f64().unwrap();
        assert!(
            cx > x && cx < x + w && cy > y && cy < y + h,
            "{name}: {element:#}"
        );
    }
    // Panel labels are text, not controls.
    let label = elements.iter().find(|e| e["name"] == "Location X").unwrap();
    assert_eq!(label["kind"], "text");
}
