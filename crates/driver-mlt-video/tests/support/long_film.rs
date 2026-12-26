//! What a published film too long to keep every decoded frame must leave in the
//! output root. Shared by the Linux and Windows live renders.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn check(output: &Path, name: &str, frames: u64) {
    let read = |suffix: &str| {
        std::fs::read(output.join(format!("{name}{suffix}")))
            .unwrap_or_else(|error| panic!("{name}{suffix}: {error}"))
    };
    let report_bytes = read(".color-observation.json");
    let report: Value = serde_json::from_slice(&report_bytes).unwrap();
    assert_eq!(report["schema"], "semwright.complete-frame-observation/3");
    assert_eq!(report["frame_count"], frames);
    assert_eq!(report["artifact"]["sha256"], sha256(&read("")));

    let digests = report["frames"].as_array().unwrap();
    assert_eq!(digests.len() as u64, frames);
    let distinct = digests
        .iter()
        .map(|frame| frame["rgba_sha256"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(distinct.len() as u64, frames, "every source frame differs");

    let samples = report["sampled_frames"].as_array().unwrap();
    assert_eq!(samples.len(), 16);
    assert_eq!(samples[0]["index"], 0);
    assert_eq!(samples[15]["index"], frames - 1);
    let mut described = BTreeSet::new();
    for sample in samples {
        let file = sample["file"].as_str().unwrap();
        let png = read(&format!(".{file}"));
        assert_eq!(sample["png_sha256"], sha256(&png), "{file}");
        assert_eq!(sample["png_bytes"], png.len() as u64, "{file}");
        described.insert(format!("{name}.{file}"));
    }

    let custody: Value = serde_json::from_slice(&read(".native-host-custody.json")).unwrap();
    assert_eq!(
        custody["original_observation"]["sha256"],
        sha256(&report_bytes)
    );
    let plan = &custody["publication_plan"];
    assert_eq!(plan["decoded_frame_count"], 16);
    assert_eq!(
        plan["frame_descriptors"],
        "original_observation.sampled_frames"
    );
    // The record's own prefix and suffix find exactly the described files.
    let (prefix, suffix) = (
        plan["decoded_frame_prefix"].as_str().unwrap(),
        plan["decoded_frame_suffix"].as_str().unwrap(),
    );
    let published = std::fs::read_dir(output)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|file| file.starts_with(prefix) && file.ends_with(suffix))
        .collect::<BTreeSet<_>>();
    assert_eq!(published, described);
}
