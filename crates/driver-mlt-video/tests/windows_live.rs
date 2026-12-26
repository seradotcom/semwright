#![cfg(target_os = "windows")]
//! Real MLT timeline renders through the Windows Driver Host sandbox
//! (AppContainer/LPAC + Job). Mirrors the editorial part of the Linux `live.rs`
//! case: sealed driver, Host-mediated runtime runner, Host-sealed melt/ffprobe/
//! ffmpeg from a pinned runtime bundle, artifacts published in the output root.
use semwright_backend_api::{Context, ProvidedCapability, Provider};
use semwright_driver_host::{DriverProvider, DriverStartupStderrCustody};
use semwright_driver_sdk::{
    ApplicationMatch, DriverInterfaces, DriverMount, DriverResources, DriverToolMount, Manifest,
    Transport, WindowsLpacCapability,
};
use semwright_policy::FilesystemGrant;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[path = "support/long_film.rs"]
mod long_film;
#[path = "support/video_join.rs"]
mod video_join;

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

fn harden(path: &Path) {
    restrict_to_owner(path, "(F)");
}

/// Directory variant: the owner ACE is inherited by everything below `path`.
fn harden_tree(path: &Path) {
    restrict_to_owner(path, "(OI)(CI)(F)");
}

fn restrict_to_owner(path: &Path, rights: &str) {
    let user = std::env::var("USERNAME").expect("Windows USERNAME");
    let principal = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
        _ => user,
    };
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(format!("{principal}:{rights}"))
        .status()
        .expect("run icacls");
    assert!(status.success(), "DACL hardening must succeed");
}

// The Host rejects \\?\ extended paths; 8.3 temp spellings are expanded.
fn canonical(path: &Path) -> PathBuf {
    semwright_driver_motion_canvas::security::canonical_path(path).unwrap()
}

fn grant(name: &str, path: &Path, write: bool) -> FilesystemGrant {
    FilesystemGrant {
        name: name.into(),
        path: canonical(path),
        read: true,
        write,
    }
}

fn mount(root: &str, read_only: bool, execute: bool) -> DriverMount {
    DriverMount {
        root: root.into(),
        read_only,
        execute,
    }
}

fn tool(
    root: &str,
    name: &str,
    sha256: String,
    mounts: &[&str],
    dependencies: &[&str],
) -> DriverToolMount {
    DriverToolMount {
        root: root.into(),
        name: name.into(),
        sha256,
        mounts: mounts.iter().map(|value| (*value).into()).collect(),
        system_config: vec![],
        dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }
}

struct Tools {
    runner: PathBuf,
    melt: PathBuf,
    ffprobe: PathBuf,
    ffmpeg: PathBuf,
}

fn manifest(executable: PathBuf, tools: &Tools) -> Manifest {
    Manifest {
        manifest_version: 1,
        protocol: 7,
        id: "mlt-video".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        publisher: "semwright-tests".into(),
        executable: executable.clone(),
        sha256: digest(&executable),
        application: ApplicationMatch {
            desktop_id: Some("org.mltframework.melt".into()),
            process_names: vec!["melt".into()],
            supported_versions: vec![],
        },
        transport: Transport::StdioV1,
        mounts: vec![
            mount("project", true, false),
            mount("media", true, false),
            mount("output", false, false),
            mount("runtime", true, false),
            mount("mlt-runtime", true, true),
            mount("scratch", false, false),
        ],
        system_config: vec![],
        secrets: vec![],
        tools: vec![
            {
                // Without registryRead the runner fails at startup with PermissionDenied. The
                // MLT tools it starts run under its token, so they need no declaration of
                // their own.
                let mut runner = tool(
                    "mlt-runner-root",
                    "mlt-runner",
                    digest(&tools.runner),
                    &["mlt-runtime", "scratch", "project", "media", "output"],
                    &["melt", "ffprobe", "ffmpeg"],
                );
                runner.windows_lpac = vec![WindowsLpacCapability::RegistryRead];
                runner
            },
            tool("melt-root", "melt", digest(&tools.melt), &[], &[]),
            tool("ffprobe-root", "ffprobe", digest(&tools.ffprobe), &[], &[]),
            tool("ffmpeg-root", "ffmpeg", digest(&tools.ffmpeg), &[], &[]),
        ],
        network: false,
        nvidia_gpu: false,
        loopback_port: None,
        resources: DriverResources {
            address_space_bytes: 4_294_967_296,
            cpu_seconds: 300,
            operation_cpu_seconds: 0,
            file_size_bytes: 1_073_741_824,
            processes: 256,
            open_files: 512,
        },
        request_timeout_ms: 300_000,
        interfaces: DriverInterfaces {
            health: true,
            host_tools: true,
            ..DriverInterfaces::default()
        },
    }
}

async fn call(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    name: &str,
    args: Value,
) -> semwright_types::Result<Value> {
    let capability = caps
        .iter()
        .find(|cap| cap.descriptor.name == name)
        .unwrap_or_else(|| panic!("missing capability {name}"));
    Provider::execute(
        provider,
        &Context {
            session: "mlt-video-windows-live".into(),
            request_id: semwright_types::unique_id(),
            cancellation: CancellationToken::new(),
        },
        &capability.descriptor,
        &args,
    )
    .await
}

async fn must(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    name: &str,
    args: Value,
) -> Value {
    match call(provider, caps, name, args).await {
        Ok(value) => value,
        Err(error) => panic!("{name} failed: {error:?}"),
    }
}

fn page_ref(value: &Value, name: &str) -> String {
    value["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"].as_str() == Some(name))
        .and_then(|row| row["reference"].as_str())
        .unwrap_or_else(|| panic!("missing live ref for {name}: {value:#}"))
        .to_owned()
}

/// Edits carry the next project ref and revision.
fn advance(value: &Value, project: &mut String, revision: &mut String) {
    *project = value["project"].as_str().unwrap().to_owned();
    *revision = value["resulting_revision"].as_str().unwrap().to_owned();
}

async fn sequence_named(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    project: &str,
    name: &str,
) -> String {
    let sequences = must(
        provider,
        caps,
        "driver.mlt-video.sequence.list",
        json!({"project":project,"limit":100}),
    )
    .await;
    page_ref(&sequences, name)
}

struct Built {
    project: String,
    revision: String,
    sequence: String,
}

/// One project with a video and an audio clip of `frames` frames each.
async fn build(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    (width, height, fps): (u64, u64, u64),
    (video, audio): (&str, &str),
    frames: u64,
    sequence_name: &str,
) -> Built {
    let created = must(
        provider,
        caps,
        "driver.mlt-video.project.create",
        json!({"profile":{"width":width,"height":height,"fps_num":fps,"fps_den":1,
            "progressive":true,"sample_aspect_num":1,"sample_aspect_den":1,
            "display_aspect_num":16,"display_aspect_den":9,"colorspace":709,"audio_channels":2}}),
    )
    .await;
    let mut project = created["project"].as_str().unwrap().to_owned();
    let mut revision = created["revision"].as_str().unwrap().to_owned();
    let made = must(
        provider,
        caps,
        "driver.mlt-video.sequence.create",
        json!({"project":project,"expected_revision":revision,"name":sequence_name}),
    )
    .await;
    advance(&made, &mut project, &mut revision);
    for (name, path) in [("Video", video), ("Audio", audio)] {
        let value = must(
            provider,
            caps,
            "driver.mlt-video.asset.import",
            json!({"project":project,"expected_revision":revision,"kind":"file",
                   "name":name,"root":"media","path":path}),
        )
        .await;
        advance(&value, &mut project, &mut revision);
    }
    for (name, kind) in [("Video Track", "video"), ("Audio Track", "audio")] {
        let current = sequence_named(provider, caps, &project, sequence_name).await;
        let value = must(
            provider,
            caps,
            "driver.mlt-video.track.create",
            json!({"project":project,"expected_revision":revision,"sequence":current,
                   "name":name,"kind":kind}),
        )
        .await;
        advance(&value, &mut project, &mut revision);
    }
    for (asset_name, track_name, clip_name) in [
        ("Video", "Video Track", "Video Clip"),
        ("Audio", "Audio Track", "Audio Clip"),
    ] {
        let assets = must(
            provider,
            caps,
            "driver.mlt-video.asset.list",
            json!({"project":project,"limit":100}),
        )
        .await;
        let current = sequence_named(provider, caps, &project, sequence_name).await;
        let tracks = must(
            provider,
            caps,
            "driver.mlt-video.track.list",
            json!({"project":project,"sequence":current,"limit":100}),
        )
        .await;
        let value = must(
            provider,
            caps,
            "driver.mlt-video.clip.insert",
            json!({"project":project,"expected_revision":revision,"sequence":current,
                   "track":page_ref(&tracks, track_name),"asset":page_ref(&assets, asset_name),
                   "start":0,"source_in":0,"source_out":frames,"name":clip_name}),
        )
        .await;
        advance(&value, &mut project, &mut revision);
    }
    let sequence = sequence_named(provider, caps, &project, sequence_name).await;
    Built {
        project,
        revision,
        sequence,
    }
}

/// A failed video-only render keeps what each media tool said beside its
/// output; the error itself never carries it. Print it for the CI log.
fn print_retained_reports(output_root: &Path, output: &str) {
    let mut paths = std::fs::read_dir(output_root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(role) = name.strip_prefix(&format!("{output}.native-video-")) else {
            continue;
        };
        let bytes = std::fs::read(&path).unwrap();
        if role.ends_with(".terminal.original.json") {
            let terminal: Value = serde_json::from_slice(&bytes).unwrap();
            println!("{role}: {:#}", terminal["same_spawn_observation"]);
        } else if role.contains(".stderr.") || role.contains(".stdout.") {
            let text = String::from_utf8_lossy(&bytes);
            println!("{role}: {}", text.chars().take(4096).collect::<String>());
        }
    }
}

async fn render(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    built: &Built,
    profile: &str,
    output_root: &Path,
    output: &str,
) -> Value {
    let (project, revision, current) = (&built.project, &built.revision, &built.sequence);
    let plan = must(
        provider,
        caps,
        "driver.mlt-video.render.plan",
        json!({"project":project,"sequence":current,"profile":profile,"output":output}),
    )
    .await;
    assert_eq!(plan["runnable"], true, "plan {profile}: {plan:#}");
    let started = must(
        provider,
        caps,
        "driver.mlt-video.render.start",
        json!({"project":project,"expected_revision":revision,"sequence":current,
               "profile":profile,"output":output}),
    )
    .await;
    let job = started["job"].as_str().unwrap().to_owned();
    let terminal = loop {
        let status = must(
            provider,
            caps,
            "driver.mlt-video.render.status",
            json!({"job":job}),
        )
        .await;
        match status["state"].as_str().unwrap() {
            "succeeded" | "failed" | "cancelled" | "unknown" => break status,
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    };
    println!("{profile} terminal: {terminal:#}");
    if terminal["state"] != "succeeded" {
        print_retained_reports(output_root, output);
    }
    assert_eq!(terminal["state"], "succeeded", "{profile}: {terminal:#}");
    must(
        provider,
        caps,
        "driver.mlt-video.render.result",
        json!({"job":job}),
    )
    .await
}

#[tokio::test]
#[ignore = "requires the pinned MLT runtime bundle on a Windows host"]
async fn real_mlt_timeline_renders_inside_windows_sandbox() {
    if std::env::var_os("SEMWRIGHT_TEST_MLT_VIDEO").is_none() {
        return;
    }
    let bundle = PathBuf::from(
        std::env::var_os("SEMWRIGHT_TEST_MLT_RUNTIME").expect("MLT runtime bundle env"),
    );
    let bin = bundle.join("bin");
    let binary = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/media");
    for name in ["red.mkv", "sine.wav"] {
        std::fs::copy(fixtures.join(name), media.path().join(name)).unwrap();
    }
    // Fixture media is made outside the sandbox with the same pinned bundle.
    let status = std::process::Command::new(bin.join("ffmpeg.exe"))
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=1920x1080:r=30:d=2",
            "-frames:v",
            "60",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "12",
            "-pix_fmt",
            "yuv420p",
            "-an",
        ])
        .arg(media.path().join("h264-source.mp4"))
        .status()
        .expect("run bundle ffmpeg");
    assert!(
        status.success(),
        "failed to create the 1080p H.264 input fixture"
    );
    let status = std::process::Command::new(bin.join("ffmpeg.exe"))
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x90:r=25",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000",
            "-map",
            "0:v",
            "-frames:v",
            "500",
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(media.path().join("long-source.mkv"))
        .args(["-map", "1:a", "-t", "20", "-ac", "2"])
        .arg(media.path().join("long-sine.wav"))
        .status()
        .expect("run bundle ffmpeg");
    assert!(status.success(), "failed to create the long input fixture");
    let executable = binary.path().join("semwright-mlt-video-driver.exe");
    std::fs::copy(
        PathBuf::from(env!("CARGO_BIN_EXE_semwright-mlt-video-driver")),
        &executable,
    )
    .unwrap();
    harden(&executable);
    let runner = binary.path().join("semwright-mlt-runtime-runner.exe");
    std::fs::copy(
        PathBuf::from(env!("CARGO_BIN_EXE_semwright-mlt-runtime-runner")),
        &runner,
    )
    .unwrap();
    harden(&runner);
    let tools = Tools {
        runner,
        melt: bin.join("melt.exe"),
        ffprobe: bin.join("ffprobe.exe"),
        ffmpeg: bin.join("ffmpeg.exe"),
    };
    // The Host seals typed tools only from executables whose DACL trusts no one else.
    // The tools stay inheriting from the bundle root, so the sandbox's grant on the
    // runtime mount still reaches them when the runner compares them by path.
    harden_tree(&bundle);

    let grants = vec![
        grant("project", project.path(), false),
        grant("media", media.path(), false),
        grant("output", output.path(), true),
        grant("runtime", runtime.path(), false),
        grant("mlt-runtime", &bundle, false),
        grant("scratch", scratch.path(), true),
        grant("mlt-runner-root", &tools.runner, false),
        grant("melt-root", &tools.melt, false),
        grant("ffprobe-root", &tools.ffprobe, false),
        grant("ffmpeg-root", &tools.ffmpeg, false),
    ];
    let helper = std::env::current_exe().expect("current test executable");
    let selected = manifest(executable.clone(), &tools);
    let original: std::sync::Arc<[u8]> = serde_json::to_vec(&selected).unwrap().into();
    let startup = DriverStartupStderrCustody::for_manifest(&selected).unwrap();
    let connected = DriverProvider::connect_with_gpu_and_retained_manifest_observed(
        (selected, original),
        state.path(),
        &helper,
        &grants,
        false,
        false,
        (None, startup.clone()),
    )
    .await;
    let provider = match connected {
        Ok(provider) => provider,
        Err(error) => {
            let snapshot = startup.snapshot();
            panic!(
                "Windows Driver Host connection: {error:?}\ndriver stderr: {}\n{:#}",
                String::from_utf8_lossy(snapshot.prefix()),
                snapshot.metadata()
            );
        }
    };
    let caps = Provider::capabilities(provider.as_ref()).await.unwrap();

    let doctor = must(&provider, &caps, "driver.mlt-video.doctor", json!({})).await;
    println!("doctor: {doctor:#}");
    assert_eq!(doctor["render_available"], true, "doctor: {doctor:#}");
    assert_eq!(doctor["network"], false);

    let small = build(
        &provider,
        &caps,
        (160, 90, 25),
        ("red.mkv", "sine.wav"),
        50,
        "Main",
    )
    .await;
    let lossless = render(
        &provider,
        &caps,
        &small,
        "lossless",
        output.path(),
        "windows-lossless.mkv",
    )
    .await;
    assert_eq!(lossless["artifact"]["root"], "output");
    assert_eq!(lossless["media"]["video"], true);
    assert_eq!(lossless["media"]["audio"], true);
    assert_eq!(lossless["media"]["width"], 160);
    assert_eq!(lossless["media"]["height"], 90);
    assert!(output.path().join("windows-lossless.mkv").is_file());

    let long = build(
        &provider,
        &caps,
        (160, 90, 25),
        ("long-source.mkv", "long-sine.wav"),
        500,
        "Long Main",
    )
    .await;
    let long_film = render(
        &provider,
        &caps,
        &long,
        "lossless-video-only",
        output.path(),
        "windows-long.mkv",
    )
    .await;
    assert_eq!(long_film["media"]["audio"], false);
    assert_eq!(long_film["media"]["frames"], 500);
    long_film::check(output.path(), "windows-long.mkv", 500);

    let full_hd = build(
        &provider,
        &caps,
        (1920, 1080, 30),
        ("h264-source.mp4", "sine.wav"),
        5,
        "H264 Main",
    )
    .await;
    let delivery = render(
        &provider,
        &caps,
        &full_hd,
        "h264-1080p",
        output.path(),
        "windows-delivery.mp4",
    )
    .await;
    assert_eq!(delivery["media"]["video"], true);
    assert_eq!(delivery["media"]["audio"], true);
    let mp4 = output.path().join("windows-delivery.mp4");
    assert!(std::fs::metadata(&mp4).unwrap().len() > 1000);
    video_join::check(
        &provider,
        &caps,
        &tools.ffmpeg,
        (media.path(), output.path()),
        &video_join::Film {
            width: 160,
            height: 90,
            frames: 45,
            repeat: 2,
        },
    )
    .await;
    if let Some(evidence) = std::env::var_os("SEMWRIGHT_TEST_MLT_EVIDENCE").map(PathBuf::from) {
        std::fs::create_dir_all(&evidence).unwrap();
        std::fs::copy(&mp4, evidence.join("windows-delivery.mp4")).unwrap();
        std::fs::write(
            evidence.join("windows-results.json"),
            serde_json::to_vec_pretty(
                &json!({"doctor":doctor,"lossless":lossless,"long_film":long_film,
                    "delivery":delivery}),
            )
            .unwrap(),
        )
        .unwrap();
    }
}
