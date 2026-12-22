#![cfg(target_os = "windows")]
//! Real Godot through the Windows Driver Host sandbox (AppContainer/LPAC + Job): a sealed driver
//! and a Host-sealed official `godot.exe` validate a small project, record a movie of it and
//! export its pack inside the project grant.
use semwright_backend_api::{Context, ProvidedCapability, Provider};
use semwright_driver_host::{DriverProvider, DriverStartupStderrCustody};
use semwright_driver_sdk::{
    ApplicationMatch, DRIVER_MANIFEST_VERSION, DRIVER_PROTOCOL_VERSION, DriverInterfaces,
    DriverMount, DriverResources, DriverSecretMount, DriverToolMount, Manifest, Transport,
};
use semwright_policy::FilesystemGrant;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

const FRAMES: usize = 30;

const PROJECT: &str = r#"config_version=5

[application]
config/name="Semwright Windows Movie"
run/main_scene="res://main.tscn"

[display]
window/size/viewport_width=320
window/size/viewport_height=180

[rendering]
renderer/rendering_method="gl_compatibility"
gl_compatibility/driver.windows="opengl3_angle"
"#;

const SCENE: &str = r#"[gd_scene load_steps=2 format=3]

[ext_resource type="Script" path="res://mover.gd" id="1"]

[node name="Main" type="Node2D"]

[node name="Mover" type="ColorRect" parent="."]
offset_right = 60.0
offset_bottom = 60.0
color = Color(1, 0.2, 0.1, 1)
script = ExtResource("1")
"#;

const SCRIPT: &str =
    "extends ColorRect\n\nfunc _process(delta: float) -> void:\n\tposition.x += 180.0 * delta\n";

const PRESETS: &str = r#"[preset.0]

name="Windows"
platform="Windows Desktop"
runnable=true
export_filter="all_resources"
include_filter=""
exclude_filter=""
export_path=""

[preset.0.options]
"#;

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

/// The Host seals drivers, tools and secrets only from files whose DACL trusts no one else.
fn harden(path: &Path) {
    let user = std::env::var("USERNAME").expect("Windows USERNAME");
    let principal = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
        _ => user,
    };
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(format!("{principal}:(F)"))
        .status()
        .expect("run icacls");
    assert!(status.success(), "DACL hardening must succeed");
}

/// Godot enters its project folder with `SetCurrentDirectory`, which needs the traverse right the
/// Host's read and write grants leave out. This entry covers folders only, so files stay
/// non-executable, and names the packages that run with the least privileges.
fn allow_traverse(path: &Path) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(["/grant", "*S-1-15-2-2:(CI)(X)"])
        .status()
        .expect("run icacls");
    assert!(status.success(), "the traverse entry must be added");
}

fn grant(name: &str, path: &Path, write: bool) -> FilesystemGrant {
    FilesystemGrant {
        name: name.into(),
        // The Host rejects \\?\ extended paths; 8.3 temp spellings are expanded.
        path: semwright_driver_motion_canvas::security::canonical_path(path).unwrap(),
        read: true,
        write,
    }
}

fn mount(root: &str, read_only: bool) -> DriverMount {
    DriverMount {
        root: root.into(),
        read_only,
        execute: false,
    }
}

fn tool(root: &str, name: &str, sha256: String, dependencies: &[&str]) -> DriverToolMount {
    DriverToolMount {
        root: root.into(),
        name: name.into(),
        sha256,
        mounts: vec!["godot-project".into(), "godot-output".into()],
        system_config: vec![],
        dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
        nvidia_gpu: false,
        resources: None,
    }
}

fn manifest(executable: &Path, godot: &Path, port: u16) -> Manifest {
    Manifest {
        manifest_version: DRIVER_MANIFEST_VERSION,
        protocol: DRIVER_PROTOCOL_VERSION,
        id: "godot".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        publisher: "semwright-tests".into(),
        executable: executable.into(),
        sha256: digest(executable),
        application: ApplicationMatch {
            desktop_id: Some("org.godotengine.Godot".into()),
            process_names: vec!["godot".into()],
            supported_versions: vec!["4.7".into()],
        },
        transport: Transport::StdioV1,
        mounts: vec![
            mount("godot-config", true),
            mount("godot-project", false),
            mount("godot-output", false),
        ],
        system_config: vec![],
        secrets: vec![DriverSecretMount {
            root: "godot-pairing".into(),
            name: "godot-pairing".into(),
        }],
        tools: vec![
            tool("godot-runtime", "godot", digest(godot), &[]),
            tool(
                "godot-export-runtime",
                "godot-export",
                digest(executable),
                &["godot"],
            ),
        ],
        network: false,
        nvidia_gpu: false,
        loopback_port: Some(port),
        resources: DriverResources {
            open_files: 512,
            processes: 64,
            cpu_seconds: 300,
            operation_cpu_seconds: 0,
            address_space_bytes: 4_294_967_296,
            file_size_bytes: 1_073_741_824,
        },
        request_timeout_ms: 180_000,
        interfaces: DriverInterfaces {
            cooperative_cancellation: true,
            events: true,
            progress: true,
            artifacts: true,
            health: true,
            native_refs: true,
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
            session: "godot-windows-live".into(),
            request_id: semwright_types::unique_id(),
            cancellation: CancellationToken::new(),
        },
        &capability.descriptor,
        &args,
    )
    .await
}

/// The video chunks of an AVI, in order.
fn avi_frames(avi: &[u8]) -> Vec<&[u8]> {
    assert!(avi.starts_with(b"RIFF") && &avi[8..12] == b"AVI ");
    let movi = avi
        .windows(4)
        .position(|window| window == b"movi")
        .expect("AVI has a movi list");
    let (mut at, mut frames) = (movi + 4, Vec::new());
    while let Some(header) = avi.get(at..at + 8) {
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let Some(body) = avi.get(at + 8..at + 8 + length) else {
            break;
        };
        match &header[..4] {
            b"00db" | b"00dc" => frames.push(body),
            b"01wb" => {}
            _ => break,
        }
        at += 8 + length + length % 2;
    }
    frames
}

#[tokio::test]
#[ignore = "requires the official Windows Godot release and the Windows Driver Host sandbox"]
async fn real_godot_records_a_movie_and_exports_inside_windows_sandbox() {
    let release = PathBuf::from(
        std::env::var_os("SEMWRIGHT_TEST_GODOT_BIN")
            .expect("SEMWRIGHT_TEST_GODOT_BIN must point to the official Windows Godot"),
    );
    let binary = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();

    let executable = binary.path().join("semwright-godot-driver.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-godot-driver"), &executable).unwrap();
    harden(&executable);
    let export = binary.path().join("semwright-godot-export.exe");
    std::fs::copy(&executable, &export).unwrap();
    harden(&export);
    let godot = binary.path().join("godot.exe");
    std::fs::copy(&release, &godot).unwrap();
    harden(&godot);
    let pairing = binary.path().join("pairing");
    std::fs::write(&pairing, format!("{}\n", "b".repeat(64))).unwrap();
    harden(&pairing);

    for (name, text) in [
        ("project.godot", PROJECT),
        ("main.tscn", SCENE),
        ("mover.gd", SCRIPT),
        ("export_presets.cfg", PRESETS),
    ] {
        std::fs::write(project.path().join(name), text).unwrap();
    }
    allow_traverse(project.path());
    allow_traverse(output.path());
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let project_id = "a".repeat(64);
    std::fs::write(
        config.path().join("config.json"),
        serde_json::to_vec(&json!({
            "port": port,
            "projects": [{
                "project": project_id,
                "mount": "godot-project",
                "secret_name": "godot-pairing"
            }],
            "runner": {"output_mount": "godot-output", "display": "windows"}
        }))
        .unwrap(),
    )
    .unwrap();

    let grants = vec![
        grant("godot-config", config.path(), false),
        grant("godot-project", project.path(), true),
        grant("godot-output", output.path(), true),
        grant("godot-pairing", &pairing, false),
        grant("godot-runtime", &godot, false),
        grant("godot-export-runtime", &export, false),
    ];
    let selected = manifest(&executable, &godot, port);
    let original: std::sync::Arc<[u8]> = serde_json::to_vec(&selected).unwrap().into();
    let startup = DriverStartupStderrCustody::for_manifest(&selected).unwrap();
    let provider = match DriverProvider::connect_with_gpu_and_retained_manifest_observed(
        (selected, original),
        state.path(),
        &std::env::current_exe().expect("current test executable"),
        &grants,
        false,
        false,
        (None, startup.clone()),
    )
    .await
    {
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

    // Run every step before judging, so one job log shows all that does not work yet.
    let mut failures = Vec::new();
    for (name, args) in [
        (
            "driver.godot.project.validate",
            json!({"project": project_id}),
        ),
        (
            "driver.godot.movie.capture",
            json!({"project": project_id, "output": "movie.avi", "frames": FRAMES, "fps": 30}),
        ),
        (
            "driver.godot.export.pack",
            json!({"project": project_id, "preset": "Windows", "output": "game.pck"}),
        ),
    ] {
        match call(&provider, &caps, name, args).await {
            Ok(value) => println!("{name}: {value:#}"),
            Err(error) => failures.push(format!("{name}: {error:?}")),
        }
    }
    if let Some(evidence) = std::env::var_os("SEMWRIGHT_TEST_GODOT_EVIDENCE") {
        let evidence = PathBuf::from(evidence);
        std::fs::create_dir_all(&evidence).unwrap();
        for name in ["movie.avi", "game.pck"] {
            if output.path().join(name).is_file() {
                std::fs::copy(output.path().join(name), evidence.join(name)).unwrap();
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    let movie = std::fs::read(output.path().join("movie.avi")).unwrap();
    let frames = avi_frames(&movie);
    assert!(
        frames.len().abs_diff(FRAMES) <= 1,
        "movie has {} frames",
        frames.len()
    );
    assert!(frames.iter().all(|frame| frame.starts_with(b"\xff\xd8")));
    assert_ne!(
        frames.first(),
        frames.last(),
        "the moving shape changes the picture"
    );
    let pack = std::fs::read(output.path().join("game.pck")).unwrap();
    assert!(pack.starts_with(b"GDPC"), "export wrote a Godot pack");
}
