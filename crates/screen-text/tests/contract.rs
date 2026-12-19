//! The payload built here must satisfy the published `screen.read_elements` contract, with and
//! without the optional parts each backend adds.
use semwright_screen_text::{
    Engine, Line, ReadOptions, Recognition, Rect, Word, build_elements, raster::Raster,
};
use serde_json::{Value, json};

fn contract() -> (Value, Value) {
    let commands: Vec<Value> =
        serde_json::from_str(include_str!("../../../schemas/commands.json")).unwrap();
    let command = commands
        .into_iter()
        .find(|c| c["name"] == "screen.read_elements")
        .expect("screen.read_elements is published");
    (
        command["input_schema"].clone(),
        command["output_schema"].clone(),
    )
}

fn recognition() -> Recognition {
    let word = |text: &str, x: f64, conf| Word {
        text: text.into(),
        bounds: Rect::new(x, 40.0, 40.0, 14.0),
        confidence: conf,
    };
    Recognition {
        engine: Engine::WindowsMediaOcr,
        width: 300,
        height: 100,
        lines: vec![Line {
            text: "Save Cancel".into(),
            bounds: Rect::new(60.0, 40.0, 140.0, 14.0),
            confidence: None,
            words: vec![word("Save", 60.0, None), word("Cancel", 160.0, Some(0.9))],
        }],
    }
}

#[test]
fn outputs_match_the_published_schema() {
    let (input, output) = contract();
    let input = jsonschema::validator_for(&input).unwrap();
    let output = jsonschema::validator_for(&output).unwrap();
    let mut raster = Raster::new(300, 100, vec![240; 30_000]).unwrap();
    for x in 50..110 {
        raster.luma[30 * 300 + x] = 90;
        raster.luma[62 * 300 + x] = 90;
    }
    for y in 30..=62 {
        raster.luma[y * 300 + 50] = 90;
        raster.luma[y * 300 + 109] = 90;
    }
    for args in [
        json!({}),
        json!({"query": "save", "include_words": true}),
        json!({"query": "Cancel", "match": "exact", "min_confidence": 0.5, "languages": ["en-US"]}),
        json!({"max_elements": 1, "detect_boxes": false, "keep_image": true, "capture": "/tmp/x"}),
    ] {
        assert!(input.is_valid(&args), "{args}");
        let options = ReadOptions::from_args(&args).unwrap();
        let mut out = build_elements(&recognition(), Some(&raster), &options);
        out["scope"] = json!("system_content_picker");
        out["capture"] = json!({"artifact": "/tmp/capture.png"});
        let errors: Vec<String> = output.iter_errors(&out).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{errors:?}\n{out:#}");
    }
    assert!(!input.is_valid(&json!({"unknown": true})));
    assert!(!input.is_valid(&json!({"languages": ["en US"]})));
}
