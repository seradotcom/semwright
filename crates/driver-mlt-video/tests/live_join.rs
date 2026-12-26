#![cfg(target_os = "linux")]
//! A real join through the Linux Driver Host sandbox. `SEMWRIGHT_TEST_JOIN` can ask for a longer
//! film: `<width>x<height>,<frames of a part>,<times to repeat the two parts>`.
use semwright_backend_api::Provider;
use semwright_driver_host::DriverProvider;
use semwright_driver_sdk::{DRIVER_PROTOCOL_VERSION, Manifest};
use semwright_policy::FilesystemGrant;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[path = "support/video_join.rs"]
mod video_join;

fn tool(name: &str) -> PathBuf {
    let path = std::env::var_os(name).unwrap_or_else(|| panic!("{name} is required"));
    PathBuf::from(path).canonicalize().unwrap()
}
fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}
fn film() -> video_join::Film {
    let text = std::env::var("SEMWRIGHT_TEST_JOIN").unwrap_or_else(|_| "160x90,45,2".into());
    let numbers = text
        .split([',', 'x'])
        .map(|value| value.parse().unwrap())
        .collect::<Vec<u64>>();
    video_join::Film {
        width: numbers[0],
        height: numbers[1],
        frames: numbers[2],
        repeat: numbers[3],
    }
}

#[tokio::test]
#[ignore = "requires MLT, FFmpeg and Bubblewrap"]
async fn reviewed_parts_join_inside_the_linux_sandbox() {
    let directories = tempfile::tempdir().unwrap();
    let base = directories.path().canonicalize().unwrap();
    let directory = |name: &str| {
        let path = base.join(name);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        path
    };
    let binaries = directory("bin");
    let binary = |name: &str, source: &str| {
        let path = binaries.join(name);
        std::fs::copy(source, &path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    };
    let driver = binary(
        "semwright-mlt-video-driver",
        env!("CARGO_BIN_EXE_semwright-mlt-video-driver"),
    );
    let runner = binary(
        "semwright-mlt-runtime-runner",
        env!("CARGO_BIN_EXE_semwright-mlt-runtime-runner"),
    );
    let (melt, ffprobe, ffmpeg) = (
        tool("SEMWRIGHT_TEST_MELT"),
        tool("SEMWRIGHT_TEST_FFPROBE"),
        tool("SEMWRIGHT_TEST_FFMPEG"),
    );
    // The published example, with the paths and digests of this computer.
    let mut manifest: Value =
        serde_json::from_str(include_str!("../driver.manifest.example.json")).unwrap();
    manifest["protocol"] = json!(DRIVER_PROTOCOL_VERSION);
    manifest["executable"] = json!(driver);
    manifest["sha256"] = json!(digest(&driver));
    let tools = [&runner, &melt, &ffprobe, &ffmpeg];
    for (entry, path) in manifest["tools"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(tools)
    {
        entry["sha256"] = json!(digest(path));
    }
    let manifest: Manifest = serde_json::from_value(manifest).unwrap();
    let grant = |name: &str, path: PathBuf, write: bool| FilesystemGrant {
        name: name.into(),
        path,
        read: true,
        write,
    };
    let (media, output) = (directory("media"), directory("output"));
    let grants = [
        grant("project", directory("project"), false),
        grant("media", media.clone(), false),
        grant("output", output.clone(), true),
        grant("scratch", directory("scratch"), true),
        grant(
            "mlt-runtime",
            melt.parent().unwrap().parent().unwrap().into(),
            false,
        ),
        grant("mlt-runner-root", runner, false),
        grant("melt-root", melt, false),
        grant("ffprobe-root", ffprobe, false),
        grant("ffmpeg-root", ffmpeg.clone(), false),
    ];
    let provider = DriverProvider::connect(
        manifest,
        &directory("state"),
        &tool("SEMWRIGHT_TEST_SANDBOX_HELPER"),
        &grants,
        false,
    )
    .await
    .unwrap();
    let caps = Provider::capabilities(provider.as_ref()).await.unwrap();
    video_join::check(&provider, &caps, &ffmpeg, (&media, &output), &film()).await;
    Provider::shutdown(provider.as_ref()).await.unwrap();
}
