#![cfg(target_os = "windows")]
//! Real Motion Canvas render through the Windows Driver Host sandbox
//! (AppContainer/LPAC + Job). Mirrors the Linux `live.rs` render case so both
//! hosts prove the same contract: sealed driver, Host-mediated Node tool,
//! pinned runtime-bundle Chromium (single process), PNG frames in the granted output root.
use semwright_backend_api::{Context, Provider};
use semwright_driver_host::DriverProvider;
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

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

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
    assert!(status.success(), "executable DACL hardening must succeed");
}

// Owner input uses the ordinary absolute Win32 spelling of the canonical path:
// the Host rejects \\?\ extended paths, and the driver requires its project root
// to be canonical (long names, real case), so 8.3 temp spellings are expanded.
fn grant(name: &str, path: &Path, write: bool) -> FilesystemGrant {
    FilesystemGrant {
        name: name.into(),
        path: semwright_driver_motion_canvas::security::canonical_path(path).unwrap(),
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

fn manifest(executable: PathBuf, node_sha256: String) -> Manifest {
    Manifest {
        manifest_version: 1,
        protocol: 7,
        id: "motion-canvas".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        publisher: "semwright-tests".into(),
        executable: executable.clone(),
        sha256: digest(&executable),
        application: ApplicationMatch {
            desktop_id: None,
            process_names: vec!["node".into()],
            supported_versions: vec!["3.17.2".into(), "Node 22.22.0".into()],
        },
        transport: Transport::StdioV1,
        mounts: vec![
            mount("project", false, false),
            mount("output", false, false),
            mount("runtime", true, true),
            mount("fontconfig", true, false),
        ],
        system_config: vec![],
        secrets: vec![],
        tools: vec![DriverToolMount {
            root: "motion-node-tool".into(),
            name: "motion-node".into(),
            sha256: node_sha256,
            mounts: vec![
                "project".into(),
                "output".into(),
                "runtime".into(),
                "fontconfig".into(),
            ],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            // Node initializes Winsock at startup; the Chromium headless shell activates
            // system COM servers. Both are declared here, for this tool only.
            windows_lpac: vec![
                WindowsLpacCapability::RegistryRead,
                WindowsLpacCapability::ComActivation,
            ],
        }],
        network: false,
        nvidia_gpu: false,
        loopback_port: None,
        resources: DriverResources {
            open_files: 512,
            processes: 256,
            cpu_seconds: 300,
            operation_cpu_seconds: 0,
            address_space_bytes: 4_294_967_296,
            file_size_bytes: 1_073_741_824,
        },
        request_timeout_ms: 300_000,
        interfaces: DriverInterfaces {
            cooperative_cancellation: true,
            progress: true,
            artifacts: true,
            health: true,
            host_tools: true,
            ..DriverInterfaces::default()
        },
    }
}

async fn call(
    provider: &DriverProvider,
    caps: &[semwright_backend_api::ProvidedCapability],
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
            session: "motion-canvas-windows-live".into(),
            request_id: semwright_types::unique_id(),
            cancellation: CancellationToken::new(),
        },
        &capability.descriptor,
        &args,
    )
    .await
}

#[tokio::test]
#[ignore = "requires pinned Node/Chromium Motion Canvas runtime on a Windows host"]
async fn real_motion_canvas_render_runs_inside_windows_sandbox() {
    if std::env::var_os("SEMWRIGHT_TEST_MOTION_CANVAS_RENDER").is_none() {
        return;
    }
    let runtime =
        PathBuf::from(std::env::var_os("SEMWRIGHT_TEST_MOTION_RUNTIME").expect("runtime root env"));
    let node =
        PathBuf::from(std::env::var_os("SEMWRIGHT_TEST_MOTION_NODE").expect("Node tool env"));
    harden(&node);
    let binary = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    // Firefox on Windows uses DirectWrite, not fontconfig; the driver contract still
    // names a read-only fontconfig root, so grant an empty one.
    let fontconfig = tempfile::tempdir().unwrap();

    let mut semantic: Value = serde_json::from_slice(include_bytes!(
        "../../../fixtures/motion-canvas/hello-text/semwright-motion.json"
    ))
    .unwrap();
    semantic["scenes"][0]["duration_ms"] = json!(10_000);
    std::fs::write(
        project.path().join("semwright-motion.json"),
        serde_json::to_vec_pretty(&semantic).unwrap(),
    )
    .unwrap();
    let executable = binary.path().join("semwright-motion-canvas-driver.exe");
    std::fs::copy(
        PathBuf::from(env!("CARGO_BIN_EXE_semwright-motion-canvas-driver")),
        &executable,
    )
    .unwrap();
    harden(&executable);

    let grants = vec![
        grant("project", project.path(), true),
        grant("output", output.path(), true),
        grant("runtime", &runtime, false),
        grant("fontconfig", fontconfig.path(), false),
        grant("motion-node-tool", &node, false),
    ];
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(
        manifest(executable.clone(), digest(&node)),
        state.path(),
        &helper,
        &grants,
        false,
    )
    .await
    .expect("Windows Driver Host connection");
    let caps = Provider::capabilities(provider.as_ref()).await.unwrap();
    let doctor = call(
        provider.as_ref(),
        &caps,
        "driver.motion-canvas.doctor",
        json!({}),
    )
    .await
    .unwrap();
    println!("doctor: {doctor:#}");
    assert_eq!(doctor["render_available"], true, "doctor: {doctor:#}");
    let inspected = call(
        provider.as_ref(),
        &caps,
        "driver.motion-canvas.project.inspect",
        json!({}),
    )
    .await
    .unwrap();
    let fingerprint = inspected["fingerprint"].as_str().unwrap().to_owned();
    let started = call(
        provider.as_ref(),
        &caps,
        "driver.motion-canvas.render.start",
        json!({"expected_fingerprint":fingerprint,"profile":{"first_frame":0,"end_frame_exclusive":30,"scale":"full","transparent":false,"timeout_ms":240000}}),
    )
    .await
    .unwrap();
    let job = started["job_ref"].as_str().unwrap().to_owned();
    let terminal = loop {
        let status = call(
            provider.as_ref(),
            &caps,
            "driver.motion-canvas.render.status",
            json!({"job_ref":job}),
        )
        .await
        .unwrap();
        match status["state"].as_str().unwrap() {
            "succeeded" | "failed" | "cancelled" => break status,
            _ => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    };
    println!("terminal: {terminal:#}");
    if terminal["state"] != "succeeded" {
        // The helper's bounded failure receipt (CI runner paths only) names the failing step.
        for entry in std::fs::read_dir(output.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let receipt = entry.path().join("native-failure-receipt.json");
            if let Ok(text) = std::fs::read_to_string(&receipt) {
                println!("native failure receipt: {text}");
            }
        }
    }
    assert_eq!(terminal["state"], "succeeded", "terminal: {terminal:#}");
    assert_eq!(terminal["artifact"]["frame_count"], 30);
    let result = call(
        provider.as_ref(),
        &caps,
        "driver.motion-canvas.render.result",
        json!({"job_ref":job}),
    )
    .await
    .unwrap();
    assert_eq!(result["state"], "succeeded");
    let artifact_dir = output
        .path()
        .join(result["artifact"]["directory"].as_str().unwrap());
    assert!(artifact_dir.join("artifact-manifest.json").is_file());
    let first = artifact_dir.join("frames/000000.png");
    let last = artifact_dir.join("frames/000029.png");
    let png =
        semwright_driver_motion_canvas::security::inspect_png(&std::fs::read(&first).unwrap())
            .unwrap();
    println!("first frame: {png:?}");
    if let Some(evidence) = std::env::var_os("SEMWRIGHT_TEST_MOTION_EVIDENCE").map(PathBuf::from) {
        std::fs::create_dir_all(&evidence).unwrap();
        std::fs::copy(
            artifact_dir.join("artifact-manifest.json"),
            evidence.join("windows-manifest.json"),
        )
        .unwrap();
        std::fs::copy(&first, evidence.join("windows-first.png")).unwrap();
        std::fs::copy(&last, evidence.join("windows-last.png")).unwrap();
    }

    // The motion library's effects read pixels back, which the first render never does.
    std::fs::write(
        project.path().join("semwright-motion.json"),
        include_bytes!("../../../fixtures/motion-canvas/motion-library/semwright-motion.json"),
    )
    .unwrap();
    let inspected = call(
        provider.as_ref(),
        &caps,
        "driver.motion-canvas.project.inspect",
        json!({}),
    )
    .await
    .unwrap();
    let rendered = call(
        provider.as_ref(),
        &caps,
        "driver.motion-canvas.render.execute",
        json!({"expected_fingerprint":inspected["fingerprint"],"profile":{"first_frame":50,"end_frame_exclusive":60,"scale":"full","transparent":false,"timeout_ms":240000}}),
    )
    .await
    .unwrap();
    assert_eq!(rendered["state"], "succeeded", "library: {rendered:#}");
    let frame = output
        .path()
        .join(rendered["artifact"]["directory"].as_str().unwrap())
        .join("frames/000059.png");
    if let Some(evidence) = std::env::var_os("SEMWRIGHT_TEST_MOTION_EVIDENCE").map(PathBuf::from) {
        std::fs::copy(&frame, evidence.join("windows-motion-library.png")).unwrap();
    }
    let mut decoder = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(&frame).unwrap(),
    ));
    decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    // Split channels leave pure red and pure blue, which no colour in the document has.
    let count = |accept: fn(&[u8]) -> bool| pixels.chunks_exact(4).filter(|p| accept(p)).count();
    let red = count(|p| p[0] > 200 && p[1] < 60 && p[2] < 90);
    let blue = count(|p| p[2] > 200 && p[0] < 60 && p[1] < 60);
    assert!(red > 100 && blue > 100, "red {red}, blue {blue}");
}
